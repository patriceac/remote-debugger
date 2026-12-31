//! Policy for the signed host's authenticated route. The host keeps the
//! stream and semaphore across awaits. A failed heartbeat is never replayed.
use serde_json::Value;

const WINDOWS: i32 = 1;
const ANDROID: i32 = 2;
const NEEDS_UPDATE: i32 = 4;
const SHUTDOWN: i32 = 8;
const PERSISTENT: i32 = 16;

fn inspect(reply: &Value) -> i32 {
    if !reply.is_object()
        || !matches!(reply["platform"], Value::Null | Value::String(_))
        || !matches!(reply["error"], Value::Null | Value::String(_))
    {
        return -1;
    }
    let mut flags = if reply["persistent"] == true {
        PERSISTENT
    } else {
        0
    };
    if reply["shuttingDown"] == true || reply["error"] == "device_shutting_down" {
        flags |= SHUTDOWN;
    }
    let session = &reply["session"];
    if session["connected"] == true {
        if reply["platform"] == "android" {
            if session["ready"] == true {
                flags |= ANDROID;
            }
        } else if session.get("ready").map_or_else(
            || session["state"].is_null() || session["state"] == "connected",
            |ready| ready == true,
        ) {
            flags |= WINDOWS;
        } else if session["state"] == "synchronizing" && reply["binaryMatched"] == false {
            flags |= NEEDS_UPDATE;
        }
    }
    flags
}

/// # Safety
/// Input must remain readable for the supplied length until return.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_heartbeat_reply(input: *const u8, len: usize) -> i32 {
    if input.is_null() || !(1..=4 * 1024 * 1024).contains(&len) {
        return -1;
    }
    serde_json::from_slice(unsafe { std::slice::from_raw_parts(input, len) })
        .map_or(-1, |value| inspect(&value))
}

const START: i32 = 0;
const RESTORE: i32 = 1;
const REFRESH: i32 = 2;
const DROP: i32 = 3;
const OPEN: i32 = 4;
const REUSE: i32 = 5;
const LEGACY: i32 = 6;
const DOWNGRADE: i32 = 7;
const STOP: i32 = 8;
const CLOSE_HEARTBEAT: i32 = 9;
const CLOSE_INPUT: i32 = 10;
const CLOSE_UPDATE: i32 = 11;
const END: i32 = 12;
const DISCONNECT: i32 = 13;
const DELAY: i32 = 14;
const CLOSE_PHONE: i32 = 15;
const DONE: i32 = 16;

const SINGLE: u32 = 1;
const DISCOVER: u32 = 2;
const CHANNEL: u32 = 4;
const STALE: u32 = 8;
const PHONE: u32 = 16;
const KEEP: u32 = 32;
const ENDING: u32 = 64;
const FAILED: u32 = 128;
const TRANSIENT: u32 = 256;

#[derive(Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Plan {
    action: i32,
    deadline_ms: i32,
    seconds: i32,
}

fn next(step: i32, facts: u32) -> Plan {
    let has = |flag| facts & flag != 0;
    let mut deadline_ms = 0;
    let action = match step {
        START => {
            deadline_ms = 20_000;
            RESTORE
        }
        RESTORE if has(SINGLE) => LEGACY,
        RESTORE if has(DISCOVER) => REFRESH,
        RESTORE | REFRESH if has(CHANNEL) && has(STALE) => DROP,
        RESTORE | REFRESH if has(CHANNEL) => {
            // Leave time to reconnect within the phone's 30-second sharing grace.
            if has(PHONE) {
                deadline_ms = 5_000;
            }
            REUSE
        }
        RESTORE | REFRESH | DROP => OPEN,
        OPEN if !has(KEEP) => DOWNGRADE,
        OPEN | DOWNGRADE | REUSE | LEGACY => DONE,
        STOP => CLOSE_HEARTBEAT,
        // Only explicit End can retry across an updater's listener replacement.
        END if has(TRANSIENT) => {
            deadline_ms = 500;
            DELAY
        }
        END | DISCONNECT => CLOSE_PHONE,
        CLOSE_PHONE if has(ENDING) || has(FAILED) => DONE,
        CLOSE_HEARTBEAT | CLOSE_INPUT | CLOSE_UPDATE | DELAY if has(FAILED) => {
            if has(ENDING) {
                CLOSE_PHONE
            } else {
                DONE
            }
        }
        CLOSE_HEARTBEAT if !has(ENDING) => DISCONNECT,
        CLOSE_HEARTBEAT | CLOSE_PHONE => CLOSE_INPUT,
        CLOSE_INPUT => CLOSE_UPDATE,
        CLOSE_UPDATE if has(ENDING) => {
            deadline_ms = 50_000;
            END
        }
        CLOSE_UPDATE => DONE,
        DELAY => END,
        _ => -1,
    };
    let seconds = match action {
        OPEN | REUSE | LEGACY | DISCONNECT => 5,
        END => 35,
        _ => 0,
    };
    Plan {
        action,
        deadline_ms,
        seconds,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_heartbeat_step(step: i32, facts: u32, plan: &mut Plan) {
    *plan = next(step, facts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ready_requires_the_correct_platform_and_legacy_requires_an_explicit_mismatch() {
        let mut reply = json!({"session":{"connected":true}});
        assert_eq!(inspect(&reply), WINDOWS);
        assert_eq!(
            inspect(&json!({"platform":42,"session":{"connected":true}})),
            -1
        );
        reply["session"]["state"] = json!("synchronizing");
        assert_eq!(inspect(&reply), 0);
        reply["binaryMatched"] = json!(false);
        assert_eq!(inspect(&reply), NEEDS_UPDATE);
        reply["platform"] = json!("android");
        assert_eq!(inspect(&reply), 0);
        reply["session"]["ready"] = json!(true);
        assert_eq!(inspect(&reply), ANDROID);
        assert_eq!(inspect(&json!({"error":"device_shutting_down"})), SHUTDOWN);
    }

    #[test]
    fn route_change_discards_the_channel_and_legacy_uses_the_probe_reply() {
        assert_eq!(next(RESTORE, DISCOVER | CHANNEL).action, REFRESH);
        assert_eq!(next(REFRESH, STALE | CHANNEL).action, DROP);
        assert_eq!(next(DROP, 0).action, OPEN);
        assert_eq!(next(OPEN, 0).action, DOWNGRADE);
        assert_eq!(next(DOWNGRADE, 0).action, DONE);
        assert_eq!(next(RESTORE, DISCOVER | SINGLE).action, LEGACY);
        assert_eq!(
            next(REFRESH, PHONE | CHANNEL),
            Plan {
                action: REUSE,
                deadline_ms: 5000,
                seconds: 5
            }
        );
    }

    #[test]
    fn end_retries_with_the_original_deadline_and_disconnect_never_retries() {
        assert_eq!(next(CLOSE_UPDATE, ENDING).deadline_ms, 50_000);
        assert_eq!(next(END, ENDING | FAILED | TRANSIENT).action, DELAY);
        assert_eq!(
            next(DELAY, ENDING),
            Plan {
                action: END,
                deadline_ms: 0,
                seconds: 35
            }
        );
        assert_eq!(next(END, ENDING | FAILED).action, CLOSE_PHONE);
        assert_eq!(next(DISCONNECT, FAILED | TRANSIENT).action, CLOSE_PHONE);
        assert_eq!(next(CLOSE_PHONE, 0).action, CLOSE_INPUT);
        assert_eq!(next(CLOSE_PHONE, FAILED).action, DONE);
        assert_eq!(next(CLOSE_INPUT, FAILED).action, DONE);
    }
}
