//! The UI thread owns both phases of the same workspace lock. Local commands
//! use the same authenticated pipe implementation as the native desktop.
use rd_local_api::{Claim, Command, Event, Instance, Request};
use serde::Deserialize;
use serde_json::Value;
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{Foundation::*, System::Threading::*};

pub struct Host {
    claim: Option<Claim>,
    listener: Option<Instance>,
}

type Post = extern "system" fn(*mut Request, *const u8, usize) -> i32;
type Signal = extern "system" fn() -> i32;
type Emit = extern "system" fn(*const u8, usize) -> i32;

// SAFETY: all callers borrow the input for the duration of one synchronous call.
unsafe fn bytes<'a>(input: *const u8, len: usize) -> Option<&'a [u8]> {
    if input.is_null() || !(1..=4 * 1024 * 1024).contains(&len) {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(input, len) })
}

/// # Safety
/// The caller lends a UTF-8 loopback path (empty for the regular workspace).
/// Use and close the returned handle only on the creating thread.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_instance_open(input: *const u8, len: usize) -> *mut Host {
    let scope = if len == 0 {
        None
    } else {
        let Some(path) = unsafe { bytes(input, len) }.and_then(|b| std::str::from_utf8(b).ok())
        else {
            return ptr::null_mut();
        };
        Some(Path::new(path))
    };
    let Ok(claim) = Claim::open(scope) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(Host {
        claim: Some(claim),
        listener: None,
    }))
}

/// # Safety
/// The UI thread exclusively borrows its live instance.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_instance_acquire(host: *mut Host) -> i32 {
    let Some(host) = (unsafe { host.as_mut() }) else {
        return -1;
    };
    match &mut host.claim {
        Some(claim) => claim.acquire().map_or(-1, i32::from),
        None => i32::from(host.listener.is_some()),
    }
}

// The fallback form runs on the entry STA. Hand it the already-held claim
// exactly once, without serializing an address or reacquiring the mutex.
thread_local! {
    static PRIMARY: std::cell::Cell<Option<Claim>> = const { std::cell::Cell::new(None) };
}

pub(super) fn show_primary(
    claim: Claim,
    show: impl FnOnce() -> io::Result<Value>,
) -> io::Result<Value> {
    PRIMARY.with(|slot| {
        let previous = slot.replace(Some(claim));
        let result = show();
        slot.set(previous);
        result
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_instance_take_primary() -> *mut Host {
    PRIMARY.take().map_or(ptr::null_mut(), |claim| {
        Box::into_raw(Box::new(Host {
            claim: Some(claim),
            listener: None,
        }))
    })
}

fn dispatch(event: Event, post: Post) -> bool {
    let Event::Request(request) = event else {
        return post(ptr::null_mut(), ptr::null(), 0) == 1;
    };
    let Ok(json) = serde_json::to_vec(&request.command) else {
        return false;
    };
    let handle = Box::into_raw(Box::new(request));
    if post(handle, json.as_ptr(), json.len()) == 1 {
        return true;
    }
    // A rejected event was never handed to the UI.
    unsafe { drop(Box::from_raw(handle)) };
    false
}

/// # Safety
/// The UI lends its instance and target bytes. Keep post alive through close.
/// Accepted requests require exactly one rd_instance_reply, even on cancellation.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_instance_listen(
    host: *mut Host,
    input: *const u8,
    len: usize,
    post: Option<Post>,
) -> i32 {
    let (Some(host), Some(post)) = (unsafe { host.as_mut() }, post) else {
        return 0;
    };
    let Some(target) = unsafe { bytes(input, len) }.and_then(|b| std::str::from_utf8(b).ok())
    else {
        return 0;
    };
    let Some(claim) = host.claim.take() else {
        return 0;
    };
    let Ok(listener) = claim.listen(Some(target.to_owned()), move |event| dispatch(event, post))
    else {
        return 0;
    };
    host.listener = Some(listener);
    1
}

/// # Safety
/// Consumes one accepted request. The reply is copied before returning.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_instance_reply(
    request: *mut Request,
    input: *const u8,
    len: usize,
) {
    if request.is_null() {
        return;
    }
    let request = unsafe { Box::from_raw(request) };
    if request.cancelled() {
        return;
    }
    let Some(mut reply) =
        unsafe { bytes(input, len) }.and_then(|b| serde_json::from_slice::<Value>(b).ok())
    else {
        request.fail("local_failed", "The request was not completed.");
        return;
    };
    if reply["ok"] == true {
        request.ok(reply["data"].take());
    } else {
        request.fail(
            reply["error"].as_str().unwrap_or("local_failed"),
            reply["message"]
                .as_str()
                .unwrap_or("The request was not completed."),
        );
    }
}

/// # Safety
/// Called once on the creating UI thread. Joins the listener before returning.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_instance_close(host: *mut Host) {
    if !host.is_null() {
        unsafe { drop(Box::from_raw(host)) };
    }
}

#[derive(Deserialize)]
struct Local {
    root: Option<PathBuf>,
    command: Command,
    interactive: bool,
}

/// # Safety
/// Input and both callbacks are lent until return. No UI lock is taken.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_instance_send_v2(
    input: *const u8,
    len: usize,
    cancel: Option<Signal>,
    emit: Option<Emit>,
) -> i32 {
    let (Some(cancel), Some(emit)) = (cancel, emit) else {
        return 0;
    };
    let Some(Local {
        root,
        command,
        interactive,
    }) = unsafe { bytes(input, len) }.and_then(|b| serde_json::from_slice(b).ok())
    else {
        return 0;
    };
    let reply = match rd_local_api::send(
        &command,
        root.as_deref(),
        || cancel() != 0,
        || interactive && rd_local_api::wake_self(),
    ) {
        Ok(value) => value,
        Err(e) => {
            return match e.kind() {
                io::ErrorKind::PermissionDenied => -1,
                io::ErrorKind::Interrupted | io::ErrorKind::TimedOut => -2,
                _ => 0,
            };
        }
    };
    if reply["id"] != command.id
        || reply["ok"] == true
            && !command.target_id.is_empty()
            && reply["targetId"] != command.target_id
    {
        return -3;
    }
    let body = reply.to_string();
    emit(body.as_ptr(), body.len())
}

fn same_process(start: FILETIME, expected: i64) -> bool {
    let ticks = ((start.dwHighDateTime as u64) << 32) | u64::from(start.dwLowDateTime);
    ticks
        .checked_add(504_911_232_000_000_000)
        .is_some_and(|start| u64::try_from(expected) == Ok(start))
}

pub(super) fn wait_parent(pid: i32, expected: i64) -> u32 {
    if pid <= 0 {
        return 0;
    }
    // SAFETY: creation time and wait use the same owned process handle.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid as u32,
        );
        if handle.is_null() {
            return match GetLastError() {
                ERROR_INVALID_PARAMETER => 0,
                e => e,
            };
        }
        let process = OwnedHandle::from_raw_handle(handle);
        let mut times = [FILETIME::default(); 4];
        let [start, end, kernel, user] = &mut times;
        if GetProcessTimes(process.as_raw_handle(), start, end, kernel, user) == 0 {
            return GetLastError();
        }
        if !same_process(*start, expected) {
            return 0;
        }
        match WaitForSingleObject(process.as_raw_handle(), 45_000) {
            WAIT_OBJECT_0 => 0,
            WAIT_TIMEOUT => ERROR_TIMEOUT,
            _ => GetLastError(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panel_holds_its_lock_and_replies_with_its_existing_target() {
        const TARGET: &str = "local-0123456789abcdef0123456789abcdef";
        extern "system" fn post(request: *mut Request, _: *const u8, _: usize) -> i32 {
            if !request.is_null() {
                let reply = br#"{"ok":true,"data":{"view":"tray"}}"#;
                unsafe { rd_instance_reply(request, reply.as_ptr(), reply.len()) };
            }
            1
        }
        // Never open the real workspace or start a desktop from this test.
        let scope = std::env::temp_dir().join(rd_local_api::identifier().unwrap());
        let mut claim = Claim::open(Some(&scope)).unwrap();
        assert!(claim.acquire().unwrap());
        let mut host = ptr::null_mut();
        show_primary(claim, || {
            host = rd_instance_take_primary();
            assert!(!host.is_null());
            assert!(rd_instance_take_primary().is_null());
            Ok(Value::Null)
        })
        .unwrap();
        assert!(rd_instance_take_primary().is_null());
        assert_eq!(
            unsafe { rd_instance_listen(host, TARGET.as_ptr(), TARGET.len(), Some(post)) },
            1
        );
        std::thread::scope(|s| {
            s.spawn(|| {
                let scope = Some(scope.as_path());
                let mut other = Claim::open(scope).unwrap();
                assert!(!other.acquire().unwrap());
                other.activate(true).unwrap();
                let command = serde_json::from_value(serde_json::json!({
                    "operation":"local.status", "id":rd_local_api::identifier().unwrap(),
                    "targetId":"", "timeoutSeconds":5
                }))
                .unwrap();
                let reply = rd_local_api::send(&command, scope, || false, || false).unwrap();
                assert_eq!(reply["targetId"], TARGET);
                assert_eq!(reply["data"]["view"], "tray");
            })
            .join()
            .unwrap();
        });
        unsafe { rd_instance_close(host) };
    }

    #[test]
    fn compares_full_creation_ticks_before_waiting() {
        let time = FILETIME {
            dwHighDateTime: 1,
            dwLowDateTime: 7,
        };
        let ticks = 504_911_232_000_000_000 + (1_i64 << 32) + 7;
        assert!(same_process(time, ticks));
        assert!(!same_process(time, ticks - 1));
        assert!(!same_process(time, -1));
    }
}
