//! The service owns enrollment ordering, cancellation and both listeners.
//! Host callbacks borrow installed configuration and cannot outlive this call.
use crate::{delivery, pipe_io::stopped, update_check};
use std::{
    ffi::{CStr, c_char, c_void},
    os::windows::io::{AsRawHandle, BorrowedHandle},
    slice, thread,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, ERROR_NOT_ENOUGH_MEMORY, HANDLE, WAIT_TIMEOUT},
    System::Threading::WaitForSingleObject,
};

pub(super) type Probe = extern "system" fn(i32) -> i32;

const UPDATE: i32 = 1;
const RESTART: i32 = 2;
pub(super) const POWER_JOURNAL: i32 = 3;
pub(super) const TRIAL: i32 = 4;
pub(super) const FEED: i32 = 5;
const STANDBY: i32 = 7;
pub(super) const READY: i32 = 8;
pub(super) const ENROLLED: i32 = 9;

pub(super) type Effect = extern "system" fn(i32) -> i32;
const QUERY_ACCESS: i32 = 1;
pub(super) const APPLICATION_ACCESS: i32 = 2;
const AFTER_COMMIT: i32 = 3;
const MIGRATE: i32 = 4;
const ENROLL: i32 = 5;

pub(super) fn busy(mut read: impl FnMut(i32) -> i32) -> bool {
    // Stop at the first blocker. A failed probe must never authorize parking.
    for fact in [UPDATE, RESTART, POWER_JOURNAL, TRIAL, FEED, STANDBY] {
        if read(fact) != 0 {
            return true;
        }
    }
    crate::delivery::active()
}

fn committed(read: Probe) -> bool {
    read(TRIAL) == 0 && read(FEED) == 0
}

fn checks_enabled(read: Probe) -> bool {
    read(READY) == 1 && read(ENROLLED) == 1
}

/// # Safety
/// The signed host borrows its stop event, pipe security descriptor, DER
/// authority, terminated publisher pin and both callbacks until return.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_service_background(
    stop: HANDLE,
    security: *mut c_void,
    authority: *const u8,
    size: i32,
    publisher: *const c_char,
    read: Probe,
    execute: Effect,
) -> i32 {
    let invalid = ERROR_INVALID_PARAMETER as i32;
    if stop.is_null()
        || security.is_null()
        || authority.is_null()
        || !(1..=256).contains(&size)
        || publisher.is_null()
    {
        return invalid;
    }
    let Ok(pin) = unsafe { CStr::from_ptr(publisher) }.to_str() else {
        return invalid;
    };
    if pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
        return invalid;
    }
    let Ok(host) = std::env::current_exe() else {
        return invalid;
    };
    let Ok(root) = crate::wts::launch::product() else {
        return invalid;
    };
    // Pin checks, mailbox paths and the fixed worker launcher must all refer
    // to the same installed product, even if a different host loads this DLL.
    let service = root.join(r"Support\RemoteDebugger.Support.exe");
    if !host.as_os_str().eq_ignore_ascii_case(service.as_os_str()) {
        return invalid;
    }
    let product = root.as_path();
    // The installer and the feed can both start SCM before committing.
    while !committed(read) {
        if unsafe { WaitForSingleObject(stop, 1000) } != WAIT_TIMEOUT {
            return 0;
        }
    }
    for step in [QUERY_ACCESS, APPLICATION_ACCESS, AFTER_COMMIT, MIGRATE] {
        if stopped(stop) {
            return 0;
        }
        let result = execute(step);
        // Query/launch ACL repairs and migration were always best effort.
        if step == AFTER_COMMIT && result != 0 {
            return invalid;
        }
    }
    if stopped(stop) {
        return 0;
    }
    // SAFETY: the C# SafeWaitHandle and byte array stay pinned through the
    // scoped join, including failures and service shutdown.
    let signal = unsafe { BorrowedHandle::borrow_raw(stop) };
    let key = unsafe { slice::from_raw_parts(authority, size as usize) };
    thread::scope(|scope| {
        let worker = thread::Builder::new()
            .name("rd-delivery".into())
            .spawn_scoped(scope, move || {
                delivery::listen(product, signal.as_raw_handle(), pin, read, execute)
            });
        let Ok(worker) = worker else {
            return ERROR_NOT_ENOUGH_MEMORY as i32;
        };
        let result =
            if !stopped(stop) && execute(ENROLL) == 0 && !stopped(stop) && checks_enabled(read) {
                update_check::serve(security, stop, product, key, read)
            } else {
                0
            };
        // A missing enrollment must not end the independent delivery listener.
        if worker.join().is_err() {
            return invalid;
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn waits_for_commit_and_only_listens_after_enrollment() {
        extern "system" fn pending(fact: i32) -> i32 {
            i32::from(matches!(fact, FEED | READY))
        }
        extern "system" fn enrolled(fact: i32) -> i32 {
            i32::from(matches!(fact, READY | ENROLLED))
        }
        extern "system" fn unavailable(_: i32) -> i32 {
            -1
        }
        assert!(busy(|_| -1));
        assert!(busy(|fact| i32::from(fact == FEED)));
        assert!(!busy(|_| 0));
        assert!(!committed(unavailable) && !checks_enabled(unavailable));
        assert!(!committed(pending) && !checks_enabled(pending));
        assert!(committed(enrolled) && checks_enabled(enrolled));
    }
}
