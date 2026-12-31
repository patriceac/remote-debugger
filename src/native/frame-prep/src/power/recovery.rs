//! One-boot authorization and session handoff. The signed broker keeps the
//! journal and performs the Windows queries. No password, bearer or raw ticket
//! is accepted here. All durations use the broker's exact 100 ns ticks.
use p256::elliptic_curve::subtle::ConstantTimeEq;
use serde::Deserialize;

const HOUR: i64 = 36_000_000_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grant<'a> {
    ticket_hash: &'a str,
    grant_hash: &'a str,
    controller_hash: &'a str,
    binary_hash: &'a str,
    boot_id: &'a str,
    operation_id: Option<&'a str>,
    controller_fingerprint: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Check {
    Issue,
    Restore,
    Return,
    Pending,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Observation<'a> {
    check: Check,
    #[serde(borrow)]
    grant: Grant<'a>,
    remaining: i64,
    binary: Option<&'a str>,
    boot: Option<&'a str>,
    operation: Option<&'a str>,
    revoked: Option<&'a str>,
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|c| c.is_ascii_hexdigit())
}

impl Observation<'_> {
    fn valid(&self) -> bool {
        let g = &self.grant;
        if !(1..=HOUR).contains(&self.remaining)
            || !hex(g.grant_hash, 64)
            || !hex(g.controller_hash, 64)
            || !hex(g.binary_hash, 64)
            || !hex(g.ticket_hash, 64)
            || g.boot_id.is_empty()
        {
            return false;
        }
        if matches!(self.check, Check::Pending) {
            return g.operation_id.is_some_and(|id| hex(id, 32))
                && g.controller_fingerprint
                    .is_some_and(|fp| hex(fp, 64) && !fp.bytes().any(|b| b.is_ascii_lowercase()))
                && self.operation != g.operation_id
                && !self.revoked.is_some_and(|hash| {
                    bool::from(hash.as_bytes().ct_eq(g.grant_hash.as_bytes()))
                });
        }
        let Some(boot) = self.boot.filter(|s| !s.is_empty()) else {
            return false;
        };
        if !self
            .binary
            .is_some_and(|binary| bool::from(binary.as_bytes().ct_eq(g.binary_hash.as_bytes())))
        {
            return false;
        }
        match self.check {
            Check::Issue => {
                boot == g.boot_id
                    && self.operation.is_some_and(|id| hex(id, 32))
                    && self.operation == g.operation_id
            }
            Check::Restore => {
                boot != g.boot_id && (self.operation.is_none() || self.operation != g.operation_id)
            }
            Check::Return => boot != g.boot_id,
            Check::Pending => false,
        }
    }
}

/// # Safety
/// The host lends the serialized grant metadata until this call returns.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_restart_authorized(input: *const u8, len: usize) -> i32 {
    if len == 0 || len > 16 * 1024 {
        return 0;
    }
    let observation = unsafe { crate::identity::bytes(input, len) }
        .and_then(|bytes| serde_json::from_slice::<Observation<'_>>(bytes).ok());
    i32::from(observation.is_some_and(|o| o.valid()))
}

// A broker instance holds the bytes under its own lock. Early sign-in can
// precede the worker, so keep its session binding across journal cleanup.
#[repr(C)]
#[derive(Default)]
struct Handoff {
    tracked: i32,
    unlocked: i32,
    early_session: i32,
    claimed: i32,
}

const BEGIN: i32 = 1;
const REMEMBER: i32 = 2;
const CLAIM: i32 = 3;
const RETURNED: i32 = 4;
const CLEANUP: i32 = 5;
const SAMPLE: i32 = 6;
const CHANGE: i32 = 7;

const NONE: i32 = 0;
const PROBE: i32 = 1;
const CLEAR: i32 = 2;
const SAVE: i32 = 4;
const CURRENT: i32 = 8;
const EARLY: i32 = 16;

#[unsafe(no_mangle)]
extern "system" fn rd_restart_step(
    state: &mut Handoff,
    event: i32,
    session: i32,
    observation: i32,
    remaining: i64,
) -> i32 {
    match event {
        BEGIN => {
            *state = Handoff::default();
            if session > 0 && observation == 1 {
                state.tracked = session;
            }
            CLEAR
        }
        SAMPLE if session > 0 && session == state.tracked => {
            state.unlocked = i32::from(observation == 1);
            NONE
        }
        REMEMBER if session > 0 && state.claimed == 0 && observation == 1 => {
            state.early_session = session;
            SAVE
        }
        CLAIM if session > 0 && state.claimed == 0 => {
            let from = if observation == 1 {
                CURRENT
            } else if state.early_session == session && (1..=HOUR).contains(&remaining) {
                EARLY
            } else {
                return NONE;
            };
            state.claimed = 1;
            state.early_session = 0;
            from | CLEAR
        }
        RETURNED if session > 0 && state.early_session == session && observation == 1 => {
            state.early_session = 0;
            CLEAR
        }
        CLEANUP => {
            state.tracked = 0;
            state.unlocked = 0;
            NONE
        }
        CHANGE if session > 0 => {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_SESSION_LOCK, WTS_SESSION_LOGOFF,
                WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
            };
            let reason = observation as u32;
            let mut effect = NONE;
            if reason == WTS_SESSION_LOGOFF && state.early_session == session {
                state.early_session = 0;
                effect |= CLEAR;
            }
            if session == state.tracked && remaining > 0 {
                match reason {
                    WTS_CONSOLE_DISCONNECT | WTS_SESSION_LOCK | WTS_SESSION_LOGOFF => {
                        state.unlocked = 0
                    }
                    WTS_CONSOLE_CONNECT | WTS_SESSION_LOGON | WTS_SESSION_UNLOCK => {
                        state.unlocked = 0;
                        effect |= PROBE;
                    }
                    _ => {}
                }
            }
            effect
        }
        _ => NONE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn existing_journal_metadata_round_trips_without_changing_the_grant() {
        let hash = "A".repeat(64);
        let record = serde_json::json!({
            "check":"restore", "remaining":1, "binary":hash, "boot":"next", "operation":null, "revoked":null,
            "grant":{"ticketHash":hash,"grantHash":hash,"controllerHash":hash,"binaryHash":hash,
                "bootId":"first","expiresUtc":"2026-01-01T00:00:00Z","operationId":null,
                "restoreUnlocked":false,"controllerFingerprint":null}
        });
        let bytes = serde_json::to_vec(&record).unwrap();
        assert_eq!(
            unsafe { rd_restart_authorized(bytes.as_ptr(), bytes.len()) },
            1
        );
        assert_eq!(
            unsafe { rd_restart_authorized(bytes.as_ptr(), bytes.len() - 1) },
            0
        );
    }

    #[test]
    fn only_a_fresh_matching_grant_can_cross_the_boot_boundary() {
        let id = "A".repeat(32);
        let hash = "B".repeat(64);
        let grant = Grant {
            ticket_hash: &hash,
            grant_hash: &hash,
            controller_hash: &hash,
            binary_hash: &hash,
            boot_id: "before",
            operation_id: Some(&id),
            controller_fingerprint: Some(&hash),
        };
        let mut state = Observation {
            check: Check::Issue,
            grant,
            remaining: HOUR,
            binary: Some(&hash),
            boot: Some("before"),
            operation: Some(&id),
            revoked: None,
        };
        assert!(state.valid());
        state.check = Check::Restore;
        state.operation = None;
        assert!(!state.valid());
        state.boot = Some("after");
        assert!(state.valid());
        state.operation = Some(&id);
        assert!(!state.valid());
        state.check = Check::Pending;
        assert!(!state.valid());
        state.operation = None;
        assert!(state.valid());
        state.revoked = Some(&hash);
        assert!(!state.valid());
        state.check = Check::Return;
        state.binary = Some("other");
        assert!(!state.valid());
        state.binary = Some(&hash);
        for expiry in [0, HOUR + 1] {
            state.remaining = expiry;
            assert!(!state.valid());
        }
    }
    #[test]
    fn countdown_is_session_bound_and_early_login_is_single_use() {
        let mut state = Handoff::default();
        assert_eq!(rd_restart_step(&mut state, BEGIN, 5, 1, 0), CLEAR);
        rd_restart_step(&mut state, SAMPLE, 5, 1, 0);
        rd_restart_step(&mut state, CHANGE, 6, 7, 5);
        assert_eq!(state.unlocked, 1);
        rd_restart_step(&mut state, CHANGE, 5, 7, 0);
        assert_eq!(state.unlocked, 1);
        rd_restart_step(&mut state, CHANGE, 5, 7, 1);
        assert_eq!(state.unlocked, 0);
        assert_eq!(rd_restart_step(&mut state, REMEMBER, 4, 1, 0), SAVE);
        rd_restart_step(&mut state, CLEANUP, 0, 0, 0);
        assert_eq!(rd_restart_step(&mut state, CLAIM, 5, 0, 1), NONE);
        assert_eq!(rd_restart_step(&mut state, CLAIM, 4, 0, 0), NONE);
        assert_eq!(rd_restart_step(&mut state, CLAIM, 4, 0, 1), EARLY | CLEAR);
        assert_eq!(rd_restart_step(&mut state, CLAIM, 4, 1, 1), NONE);
        rd_restart_step(&mut state, BEGIN, 1, 0, 0);
        rd_restart_step(&mut state, REMEMBER, 4, 1, 0);
        assert_eq!(rd_restart_step(&mut state, CHANGE, 4, 6, 0), CLEAR);
        assert_eq!(rd_restart_step(&mut state, CLAIM, 4, 0, 1), NONE);
    }
}
