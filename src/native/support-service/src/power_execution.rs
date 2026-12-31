//! Fixed local power operations for the signed broker. No executable, machine
//! name, command line, credential or arbitrary privilege crosses this ABI.
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Security::*,
        System::{Registry::*, Services::*, Shutdown::*, Threading::*},
    },
    w,
};

#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    Save = 1,
    PrepareLogin,
    Countdown,
    Console,
    Commit,
    Rollback,
}

type Console = extern "system" fn(i32) -> u32;
type Apply = extern "system" fn(Step, Option<Console>) -> i32;

// Preflight only consumes observations, never a password. Probe boot readiness
// at most once and only when an automatic return would otherwise be possible.
const LOCAL: u32 = 1;
const PENDING: u32 = 2;
const AUTOMATIC: u32 = 4;
const SECRET: u32 = 8;
const INTERACTIVE: u32 = 16;
const MATCHING: u32 = 32;
const EXISTING_RETURN: i32 = 0x100;

fn preflight(facts: u32, boot_ready: impl FnOnce() -> bool) -> i32 {
    if facts & !63 != 0 {
        return -1;
    }
    let constraint = if facts & LOCAL == 0 {
        1
    } else if facts & (PENDING | AUTOMATIC | SECRET) != 0 {
        2
    } else if facts & INTERACTIVE != 0 {
        3
    } else {
        return if boot_ready() { 0 } else { 4 };
    };
    let existing = AUTOMATIC | SECRET | MATCHING;
    if facts & (existing | INTERACTIVE) == existing && boot_ready() {
        constraint | EXISTING_RETURN
    } else {
        constraint
    }
}

#[unsafe(no_mangle)]
extern "system" fn rd_power_preflight(facts: u32, boot_ready: extern "system" fn() -> i32) -> i32 {
    preflight(facts, || boot_ready() == 1)
}

// Only start changing Windows after durable recovery is available. If Windows
// rejects the request or the final journal write fails, undo temporary state.
fn issue(once: bool, mut apply: impl FnMut(Step) -> bool) -> bool {
    if !apply(Step::Save) {
        return false;
    }
    if (!once || apply(Step::PrepareLogin))
        && apply(Step::Countdown)
        && apply(Step::Console)
        && apply(Step::Commit)
    {
        return true;
    }
    apply(Step::Rollback);
    false
}

#[unsafe(no_mangle)]
extern "system" fn rd_power_issue(restart: i32, once: i32, apply: Apply) -> i32 {
    let console: Console = match (restart, once) {
        (0, 0) => shutdown,
        (1, 0 | 1) => reboot,
        _ => return 0,
    };
    i32::from(issue(once == 1, |step| {
        apply(step, (step == Step::Console).then_some(console)) == 1
    }))
}

fn last_error() -> u32 {
    unsafe { GetLastError().max(1) }
}

// A console request must already be running inside the host's validated
// impersonation scope. Never substitute the broker process token on failure.
fn console_token(session: i32) -> Result<OwnedHandle, u32> {
    if session <= 0 {
        return Err(ERROR_ACCESS_DENIED);
    }
    unsafe {
        let mut token = null_mut();
        if OpenThreadToken(
            GetCurrentThread(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            1,
            &mut token,
        ) == 0
        {
            return Err(last_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut observed = 0i32;
        let mut size = 0;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenSessionId,
            (&raw mut observed).cast(),
            4,
            &mut size,
        ) == 0
            || size != 4
            || observed != session
        {
            return Err(ERROR_ACCESS_DENIED);
        }
        Ok(token)
    }
}

// Limit adjustment to the existing right on this token and restore its prior
// state immediately, including when Windows rejects a countdown or abort.
fn with_shutdown_right(token: HANDLE, run: impl FnOnce() -> u32) -> u32 {
    unsafe {
        let mut rights = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        if LookupPrivilegeValueW(null(), SE_SHUTDOWN_NAME, &mut rights.Privileges[0].Luid) == 0 {
            return last_error();
        }
        rights.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        let mut previous = TOKEN_PRIVILEGES::default();
        SetLastError(0);
        if AdjustTokenPrivileges(
            token,
            0,
            &rights,
            size_of::<TOKEN_PRIVILEGES>() as u32,
            &mut previous,
            &mut 0,
        ) == 0
        {
            return last_error();
        }
        let error = GetLastError();
        if error != 0 {
            return error;
        }
        let result = run();
        if previous.PrivilegeCount != 0 {
            AdjustTokenPrivileges(token, 0, &previous, 0, null_mut(), null_mut());
        }
        result
    }
}

fn countdown(session: i32, restart: bool) -> u32 {
    let token = match console_token(session) {
        Ok(token) => token,
        Err(error) => return error,
    };
    let message = if restart {
        w!("Remote Debugger: restart")
    } else {
        w!("Remote Debugger: shutdown")
    };
    with_shutdown_right(token.as_raw_handle(), || {
        if unsafe { InitiateSystemShutdownExW(null(), message, 10, 0, restart.into(), 0x80040000) }
            == 0
        {
            last_error()
        } else {
            0
        }
    })
}

extern "system" fn shutdown(session: i32) -> u32 {
    countdown(session, false)
}
extern "system" fn reboot(session: i32) -> u32 {
    countdown(session, true)
}

// The only non-impersonated operation is aborting our own pending countdown
// during SCM stop. That path lends the signed service's existing token.
#[unsafe(no_mangle)]
extern "system" fn rd_power_abort(session: i32, stop_token: HANDLE, aborted: &mut i32) -> u32 {
    *aborted = 0;
    let token;
    let handle = if stop_token.is_null() {
        token = match console_token(session) {
            Ok(t) => t,
            Err(error) => return error,
        };
        token.as_raw_handle()
    } else if session == 0 {
        stop_token
    } else {
        return ERROR_ACCESS_DENIED;
    };
    with_shutdown_right(handle, || {
        *aborted = i32::from(unsafe { AbortSystemShutdownW(null()) } != 0);
        0
    })
}

#[unsafe(no_mangle)]
extern "system" fn rd_power_start_mode(mode: &mut u32) -> u32 {
    unsafe {
        let error = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SYSTEM\CurrentControlSet\Services\RemoteDebuggerSupport"),
            w!("Start"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (mode as *mut u32).cast(),
            &mut 4,
        );
        if error == 0 && !(2..=4).contains(mode) {
            ERROR_INVALID_DATA
        } else {
            error
        }
    }
}

// The existing one-time recovery flow always requires automatic startup of
// this exact service. Never accept a service name, binary path or start mode.
#[unsafe(no_mangle)]
extern "system" fn rd_power_recovery_start() -> u32 {
    ensure_recovery()
}

pub(super) fn ensure_recovery() -> u32 {
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return last_error();
        }
        let service = OpenServiceW(manager, w!("RemoteDebuggerSupport"), SERVICE_CHANGE_CONFIG);
        let error = if service.is_null() {
            last_error()
        } else {
            let ok = ChangeServiceConfigW(
                service,
                SERVICE_NO_CHANGE,
                SERVICE_AUTO_START,
                SERVICE_NO_CHANGE,
                null(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
                null(),
            );
            let result = if ok == 0 { last_error() } else { 0 };
            CloseServiceHandle(service);
            result
        };
        CloseServiceHandle(manager);
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn existing_configuration_and_interactive_policy_block_one_time_login() {
        assert_eq!(preflight(LOCAL, || true), 0);
        assert_eq!(preflight(LOCAL, || false), 4);
        assert_eq!(preflight(LOCAL | INTERACTIVE, || unreachable!()), 3);
        for flag in [PENDING, AUTOMATIC, SECRET] {
            assert_eq!(preflight(LOCAL | flag, || unreachable!()), 2);
        }
        let configured = LOCAL | AUTOMATIC | SECRET | MATCHING;
        assert_eq!(preflight(configured, || true), 2 | EXISTING_RETURN);
        assert_eq!(preflight(configured | INTERACTIVE, || unreachable!()), 2);
        assert_eq!(preflight(0, || unreachable!()), 1);
    }
    #[test]
    fn recovery_precedes_changes_and_rejected_operations_roll_back() {
        use Step::*;
        let mut calls = Vec::new();
        assert!(issue(false, |s| {
            calls.push(s);
            true
        }));
        assert_eq!(calls, [Save, Countdown, Console, Commit]);
        for failure in [Save, PrepareLogin, Countdown, Console, Commit] {
            calls.clear();
            assert!(!issue(true, |s| {
                calls.push(s);
                s != failure
            }));
            let steps = [Save, PrepareLogin, Countdown, Console, Commit];
            let mut expected = steps[..=steps.iter().position(|&s| s == failure).unwrap()].to_vec();
            if failure != Save {
                expected.push(Rollback);
            }
            assert_eq!(calls, expected);
        }
    }
}
