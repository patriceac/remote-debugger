//! The service owns enrollment ordering, cancellation and both listeners.
//! Host callbacks borrow installed configuration and cannot outlive this call.
use crate::{delivery, pipe_io::stopped, update_check};
use std::{
    ffi::c_void,
    os::windows::io::{AsRawHandle, BorrowedHandle},
    thread,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, ERROR_NOT_ENOUGH_MEMORY, HANDLE, WAIT_TIMEOUT},
    System::Threading::WaitForSingleObject,
};

pub(super) type Probe<'a> = &'a (dyn Fn(i32) -> i32 + Sync);

pub(super) const UPDATE: i32 = 1;
pub(super) const POWER_JOURNAL: i32 = 3;
pub(super) const TRIAL: i32 = 4;
pub(super) const FEED: i32 = 5;
pub(super) const STANDBY: i32 = 7;
pub(super) const READY: i32 = 8;
pub(super) const ENROLLED: i32 = 9;

pub(super) type Effect<'a> = &'a (dyn Fn(i32) -> i32 + Sync);
pub(super) const QUERY_ACCESS: i32 = 1;
pub(super) const APPLICATION_ACCESS: i32 = 2;
pub(super) const AFTER_COMMIT: i32 = 3;
pub(super) const ENROLL: i32 = 5;

pub(super) fn busy(mut read: impl FnMut(i32) -> i32) -> bool {
    // Stop at the first blocker. A failed probe must never authorize parking.
    for fact in [UPDATE, POWER_JOURNAL, TRIAL, FEED, STANDBY] {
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

pub(super) fn background(
    stop: HANDLE,
    security: *mut c_void,
    key: &[u8],
    pin: &str,
    read: Probe,
    execute: Effect,
) -> i32 {
    let invalid = ERROR_INVALID_PARAMETER as i32;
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
    // to the same installed product.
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
    for step in [QUERY_ACCESS, APPLICATION_ACCESS, AFTER_COMMIT] {
        if stopped(stop) {
            return 0;
        }
        let result = execute(step);
        // Query and launch ACL repairs are best effort.
        if step == AFTER_COMMIT && result != 0 {
            return invalid;
        }
    }
    if stopped(stop) {
        return 0;
    }
    // The owning service keeps the stop event alive through the scoped join.
    let signal = unsafe { BorrowedHandle::borrow_raw(stop) };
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
        fn pending(fact: i32) -> i32 {
            i32::from(matches!(fact, FEED | READY))
        }
        fn enrolled(fact: i32) -> i32 {
            i32::from(matches!(fact, READY | ENROLLED))
        }
        fn unavailable(_: i32) -> i32 {
            -1
        }
        assert!(busy(|_| -1));
        assert!(busy(|fact| i32::from(fact == FEED)));
        assert!(!busy(|_| 0));
        assert!(!committed(&unavailable) && !checks_enabled(&unavailable));
        assert!(!committed(&pending) && !checks_enabled(&pending));
        assert!(committed(&enrolled) && checks_enabled(&enrolled));
    }
}
