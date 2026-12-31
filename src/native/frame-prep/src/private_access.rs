//! Windows private access. The caller serializes each controller's lease and
//! signs the exact HTTP body with its Windows key. No private keys cross the ABI.
mod roster;

use serde::Deserialize;
use serde_json::{Value, json};
use std::slice;

#[derive(Default)]
#[repr(C)]
pub struct ControllerLease {
    until: i64,
    revoked: i32,
}

#[derive(Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Action {
    Deny,
    Cached,
    Profile,
    CheckPeer,
    CheckSelf,
    Allow,
    ForgetPeer,
    RemoveSelf,
    Unavailable,
}

const MATCH: u32 = 1;
const PROTECTED: u32 = 2;
const REMOVED: u32 = 4;
const IDENTIFIED: u32 = 8;

// A 410 invalidates the session *before* checking which membership was lost.
// An outage during that second request cannot restore an old lease.
#[unsafe(no_mangle)]
pub extern "system" fn rd_controller_authorize(
    state: &mut ControllerLease,
    event: i32,
    now: i64,
    facts: u32,
    status: i32,
) -> Action {
    use Action::*;
    let decision = match event {
        3 if state.revoked != 0 => match status {
            410 => RemoveSelf,
            204 => ForgetPeer,
            _ => Deny,
        },
        _ if state.revoked != 0 => Deny,
        0 if facts & MATCH != 0 && now < state.until => Cached,
        0 => Profile,
        1 if facts & REMOVED != 0 => Deny,
        1 if facts & PROTECTED == 0 => Allow,
        1 if facts & IDENTIFIED != 0 => CheckPeer,
        2 => match status {
            204 => Allow,
            410 => {
                state.revoked = 1;
                state.until = 0;
                CheckSelf
            }
            403 => Deny,
            _ => Unavailable,
        },
        _ => Deny,
    };
    if decision == Allow {
        state.until = now.saturating_add(10_000);
    }
    decision
}

fn hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// # Safety
/// A non-null pointer lends exactly length UTF-16 code units for the call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_private_identity(
    value: *const u16,
    length: i32,
    protected: i32,
) -> i32 {
    if protected == 0 {
        return i32::from(value.is_null());
    }
    if value.is_null() || length != 64 {
        return 0;
    }
    let id = unsafe { slice::from_raw_parts(value, 64) };
    i32::from(id.iter().all(|unit| matches!(unit, 48..=57 | 65..=70)))
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Command {
    Access {
        fingerprint: String,
        local: Option<String>,
        controller: Option<String>,
        mobile_hash: Option<String>,
    },
    Grant {
        fingerprint: String,
        removed: bool,
    },
    Discover,
    Discovery {
        fingerprint: String,
        ticket: String,
        mobile_hash: Option<String>,
    },
    Accept {
        ticket: String,
        removed: bool,
        mobile_hash: Option<String>,
    },
    Response {
        field: String,
        payload: Value,
    },
    Removal {
        profile: String,
        current: Option<String>,
        fingerprint: String,
        stored: Option<String>,
    },
    Roster {
        local: String,
        remove: Option<String>,
        approve: Option<Value>,
    },
    Snapshot {
        reply: Value,
        local: Option<String>,
        remove: Option<String>,
    },
    Members {
        live: Vec<String>,
        rows: Vec<roster::Row>,
    },
    Reconcile {
        saved: Vec<roster::Row>,
        rows: Vec<roster::Row>,
    },
}

fn request(
    path: &str,
    controller: bool,
    mut payload: Value,
    mobile_hash: Option<String>,
) -> Option<Value> {
    if let Some(key) = mobile_hash {
        if !hash(&key) {
            return None;
        }
        payload["controllerKeySha256"] = json!(key);
    }
    Some(json!({"path":path, "controller":controller, "payload":payload}))
}

fn query(bytes: &[u8]) -> Option<Vec<u8>> {
    use Command::*;
    let result = match serde_json::from_slice::<Command>(bytes).ok()? {
        Access {
            fingerprint,
            local,
            controller,
            mobile_hash,
        } => {
            if !hash(&fingerprint) || controller.as_deref().is_some_and(|s| !hash(s)) {
                return None;
            }
            let fingerprint = fingerprint.to_ascii_uppercase();
            let mut payload = json!({"fingerprint":fingerprint,"mobile":mobile_hash.is_some()});
            if controller.is_some() || mobile_hash.is_some() {
                payload["controllerFingerprint"] = json!(controller);
            }
            request(
                "/v1/access",
                local.as_ref() != Some(&fingerprint),
                payload,
                mobile_hash,
            )?
        }
        Grant {
            fingerprint,
            removed: false,
        } if hash(&fingerprint) => request(
            "/v1/grant",
            true,
            json!({"fingerprint":fingerprint.to_ascii_uppercase()}),
            None,
        )?,
        Discover => request("/v1/discover", true, json!({}), None)?,
        Discovery {
            fingerprint,
            ticket,
            mobile_hash,
        } if hash(&ticket) && hash(&fingerprint) => request(
            "/v1/access",
            false,
            json!({"fingerprint":fingerprint,"mobile":mobile_hash.is_some(),"discovery":ticket}),
            mobile_hash,
        )?,
        Accept {
            ticket,
            removed: false,
            mobile_hash,
        } if hash(&ticket) => request(
            "/v1/accept",
            false,
            json!({"ticket":ticket,"mobile":mobile_hash.is_some()}),
            mobile_hash,
        )?,
        Response { field, payload }
            if matches!(field.as_str(), "ticket" | "controllerFingerprint") =>
        {
            let value = payload.get(field)?.as_str()?;
            if !hash(value) {
                return None;
            }
            json!(value)
        }
        Removal {
            profile,
            current,
            fingerprint,
            stored,
        } => json!(
            !profile.is_empty()
                && current.as_ref() == Some(&profile)
                && hash(&fingerprint)
                && stored.is_some_and(|id| id.eq_ignore_ascii_case(&fingerprint))
        ),
        Roster {
            local,
            remove,
            approve,
        } => return roster::body(local, remove, approve),
        Snapshot {
            reply,
            local,
            remove,
        } => roster::snapshot(reply, local.as_deref(), remove.as_deref())?,
        Members { live, rows } => roster::members(live, rows),
        Reconcile { saved, rows } => roster::reconcile(saved, rows),
        _ => return None,
    };
    serde_json::to_vec(&result).ok()
}

/// # Safety
/// Input is borrowed for this call. The callback copies the result synchronously.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_private_query(
    input: *const u8,
    len: usize,
    emit: extern "system" fn(*const u8, usize) -> i32,
) -> i32 {
    if input.is_null() || !(1..=4 * 1024 * 1024).contains(&len) {
        return 0;
    }
    match query(unsafe { slice::from_raw_parts(input, len) }) {
        Some(output) => emit(output.as_ptr(), output.len()),
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_current_lease_is_reusable_and_removal_is_sticky() {
        use Action::*;
        let mut state = ControllerLease::default();
        let mut next = |event, tick, facts, status| {
            rd_controller_authorize(&mut state, event, tick, facts, status)
        };
        assert_eq!(next(0, 0, 0, 0), Profile);
        assert_eq!(next(1, 0, PROTECTED | REMOVED | IDENTIFIED, 0), Deny);
        assert_eq!(next(1, 0, PROTECTED | IDENTIFIED, 0), CheckPeer);
        assert_eq!(next(2, 0, 0, 204), Allow);
        assert_eq!(next(0, 9999, MATCH, 0), Cached);
        assert_eq!(next(0, 9999, 0, 0), Profile);
        assert_eq!(next(0, 10000, MATCH, 0), Profile);
        assert_eq!(next(2, 10001, 0, 503), Unavailable);
        assert_eq!(next(2, 10002, 0, 410), CheckSelf);
        assert_eq!(next(0, 10003, MATCH, 0), Deny);
        assert_eq!(next(3, 10004, 0, 204), ForgetPeer);
        assert_eq!(next(3, 10005, 0, 410), RemoveSelf);
        assert_eq!(next(2, 10006, 0, 204), Deny);
    }

    #[test]
    fn access_binds_mobile_hash_and_rejects_removed_grants_and_stale_removals() {
        let id = "A".repeat(64);
        let ask = |v: Value| {
            query(&serde_json::to_vec(&v).unwrap())
                .map(|b| serde_json::from_slice::<Value>(&b).unwrap())
        };
        let access =
            ask(json!({"kind":"access","fingerprint":id,"local":id,"mobileHash":id})).unwrap();
        assert_eq!(access["controller"], false);
        assert_eq!(access["payload"]["controllerKeySha256"], id);
        assert!(ask(json!({"kind":"grant","fingerprint":id,"removed":true})).is_none());
        assert_eq!(
            ask(
                json!({"kind":"removal","profile":"a","current":"a","fingerprint":id,"stored":"B".repeat(64)})
            ),
            Some(json!(false))
        );
    }
}
