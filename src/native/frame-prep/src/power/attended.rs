//! Controller-side restart checks. Only preflight metadata crosses the ABI.
use serde::Deserialize;
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Desktop {
    machine: String,
    account_sid: String,
    boot_id: String,
    sign_in_screen_available: bool,
}

impl Desktop {
    fn complete(&self) -> bool {
        self.sign_in_screen_available
            && [&self.boot_id, &self.machine, &self.account_sid]
                .iter()
                .all(|s| !s.trim().is_empty() && !s.contains('\0'))
    }
}

fn same_machine(a: &str, b: &str) -> bool {
    let a: Vec<_> = a.encode_utf16().collect();
    let b: Vec<_> = b.encode_utf16().collect();
    unsafe {
        CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
            == CSTR_EQUAL
    }
}

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "camelCase")]
enum Check {
    Offer {
        restart: bool,
        before: Desktop,
    },
    Restore {
        unlocked: bool,
    },
    Returned {
        before: Desktop,
        now: Option<Desktop>,
        matched: bool,
    },
}

// Match the host's RestartSignInCheck. Only an explicit Ready permits continuation.
const WAITING: i32 = 0;
const MANUAL: i32 = 1;
const READY: i32 = 2;

fn decide(check: Check) -> i32 {
    match check {
        Check::Offer {
            restart: true,
            before,
        } if before.complete() => READY,
        Check::Restore { unlocked: true } => READY,
        Check::Returned {
            before,
            now,
            matched: true,
        } if before.complete() => {
            let Some(now) = now.filter(Desktop::complete) else {
                return WAITING;
            };
            if now.boot_id == before.boot_id {
                WAITING
            } else if before.account_sid.eq_ignore_ascii_case(&now.account_sid)
                && same_machine(&before.machine, &now.machine)
            {
                READY
            } else {
                MANUAL
            }
        }
        _ => MANUAL,
    }
}

/// # Safety
/// The host lends the UTF-8 metadata for this call only.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_attended_restart(input: *const u8, len: usize) -> i32 {
    if len == 0 || len > 16 * 1024 {
        return MANUAL;
    }
    unsafe { crate::identity::bytes(input, len) }
        .and_then(|bytes| serde_json::from_slice(bytes).ok())
        .map_or(MANUAL, decide)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn check(request: Value) -> i32 {
        let bytes = serde_json::to_vec(&request).unwrap();
        unsafe { rd_attended_restart(bytes.as_ptr(), bytes.len()) }
    }

    #[test]
    fn only_a_confirmed_unlocked_restart_is_eligible() {
        for unlocked in [json!(false), json!("true"), Value::Null] {
            assert_eq!(
                check(json!({"check":"restore","unlocked":unlocked})),
                MANUAL
            );
        }
        assert_eq!(check(json!({"check":"restore","unlocked":true})), READY);
    }

    #[test]
    fn requires_same_device_and_account_on_a_new_boot() {
        let before = json!({"machine":"PC","accountSid":"S-1-5-21-1","bootId":"a","signInScreenAvailable":true});
        assert_eq!(
            check(json!({"check":"offer","before":before,"restart":true})),
            READY
        );
        assert_eq!(
            check(json!({"check":"offer","before":before,"restart":false})),
            MANUAL
        );
        let mut req = json!({"check":"returned","before":before,"now":before,"matched":true});
        assert_eq!(check(req.clone()), WAITING);
        req["now"]["bootId"] = json!("b");
        req["now"]["machine"] = json!("pc");
        assert_eq!(check(req.clone()), READY);
        for (field, value, expected) in [
            ("accountSid", json!("S-1-5-21-2"), MANUAL),
            ("machine", json!("OTHER"), MANUAL),
            ("bootId", json!(" "), WAITING),
            ("signInScreenAvailable", json!(false), WAITING),
        ] {
            let mut other = req.clone();
            other["now"][field] = value;
            assert_eq!(check(other), expected);
        }
        req["matched"] = json!(false);
        assert_eq!(check(req), MANUAL);
    }
}
