//! Scoped Windows sleep requests and power-journal policy. The signed broker
//! retains the verified caller, account checks, journal and all credentials.
mod attended;
mod recovery;
mod returning;

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::{
    Win32::{
        Foundation::{GetLastError, INVALID_HANDLE_VALUE},
        System::{
            Power::{
                PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
            },
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
    },
    core::w,
};

// A request is tied to a process handle, not to the acquiring thread.
// Neither reason requests the display or changes the user's power plan.
pub struct Lease(OwnedHandle);
impl Drop for Lease {
    fn drop(&mut self) {
        unsafe {
            PowerClearRequest(self.0.as_raw_handle(), PowerRequestSystemRequired);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_power_hold(update: i32, error: &mut u32) -> *mut Lease {
    *error = 0;
    let reason = match update {
        0 => w!("Remote Debugger support session is active."),
        1 => w!("Remote Debugger is downloading or applying a signed update."),
        _ => return std::ptr::null_mut(),
    };
    let context = REASON_CONTEXT {
        Version: 0,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 {
            SimpleReasonString: reason.cast_mut(),
        },
    };
    unsafe {
        let handle = PowerCreateRequest(&context);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            *error = GetLastError();
            return std::ptr::null_mut();
        }
        let handle = OwnedHandle::from_raw_handle(handle);
        if PowerSetRequest(handle.as_raw_handle(), PowerRequestSystemRequired) == 0 {
            *error = GetLastError();
            return std::ptr::null_mut();
        }
        Box::into_raw(Box::new(Lease(handle)))
    }
}

/// # Safety
/// Pass each non-null value returned by rd_power_hold here exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_power_release(lease: *mut Lease) {
    if !lease.is_null() {
        unsafe { drop(Box::from_raw(lease)) };
    }
}

/// # Safety
/// The caller pins length UTF-16 code units for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_power_active(paired: i32, state: *const u16, length: i32) -> i32 {
    if paired != 1 || state.is_null() || !(1..=12).contains(&length) {
        return 0;
    }
    let state = unsafe { std::slice::from_raw_parts(state, length as usize) };
    i32::from(
        ["connected", "updating", "reconnecting"]
            .iter()
            .any(|name| state.iter().copied().eq(name.encode_utf16())),
    )
}

const ISSUED: u32 = 1;
const RESTART: u32 = 2;
const GRANT: u32 = 4;
const ONE_TIME: u32 = 8;
const WINDOWS_STOP: u32 = 16;
const UNLOCKED: u32 = 32;
const RETURNED: u32 = 64;

const PENDING: u32 = 1;
const PRESERVE: u32 = 2;
const REMEMBER_UNLOCKED: u32 = 4;
const TRACK: u32 = 8;
const CLEANUP: u32 = 16;
const ABANDON: u32 = 32;

// Relative ticks preserve the exact DateTimeOffset boundary. Callers must
// independently match boot, identity, operation ID and grant before acting.
#[unsafe(no_mangle)]
pub extern "system" fn rd_power_plan(
    flags: u32,
    remaining: i64,
    countdown: i64,
    tracked: i32,
    changed: i32,
) -> u32 {
    let mut plan = 0;
    if flags & ISSUED == 0 || remaining <= 0 || flags & RETURNED != 0 {
        plan |= CLEANUP;
    }
    if flags & ISSUED == 0 {
        return plan;
    }
    if flags & GRANT != 0 && tracked > 0 && tracked == changed && countdown > 0 {
        plan |= TRACK;
    }
    if remaining > 0 {
        if flags & RESTART != 0 {
            plan |= PENDING;
            if flags & ONE_TIME == 0 {
                plan |= ABANDON;
            }
        }
        if flags & WINDOWS_STOP != 0 {
            plan |= PRESERVE;
            if tracked > 0 && flags & (UNLOCKED | GRANT) == UNLOCKED | GRANT && countdown <= 0 {
                plan |= REMEMBER_UNLOCKED;
            }
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_paired_active_sessions_keep_system_awake() {
        for (state, active) in [
            ("connected", 1),
            ("reconnecting", 1),
            ("updating", 1),
            ("disconnected", 0),
            ("connected\0", 0),
        ] {
            let text: Vec<u16> = state.encode_utf16().collect();
            for paired in [0, 1] {
                assert_eq!(
                    unsafe { rd_power_active(paired, text.as_ptr(), text.len() as i32) },
                    paired * active
                );
            }
        }
    }
    #[test]
    fn countdown_and_shutdown_have_distinct_recovery_boundaries() {
        let flags = ISSUED | RESTART | GRANT | UNLOCKED;
        assert_eq!(rd_power_plan(flags, 10, 1, 7, 7), PENDING | TRACK | ABANDON);
        assert_eq!(rd_power_plan(flags | ONE_TIME, 10, 1, 7, 8), PENDING);
        assert_eq!(
            rd_power_plan(flags | WINDOWS_STOP, 10, 0, 7, 7),
            PENDING | PRESERVE | REMEMBER_UNLOCKED | ABANDON
        );
        assert_eq!(rd_power_plan(flags | WINDOWS_STOP, 0, 0, 7, 7), CLEANUP);
        assert_eq!(rd_power_plan(flags & !ISSUED, 10, 1, 7, 7), CLEANUP);
        assert_eq!(
            rd_power_plan(flags | RETURNED, 10, 0, 7, 7) & CLEANUP,
            CLEANUP
        );
    }
}
