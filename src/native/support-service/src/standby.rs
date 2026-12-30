//! Single-instance standby handoff. The host verifies the exact SCM service
//! and checks the live worker under the same lock used at replacement.
use super::broker::{exact, stopped, transfer};
use serde_json::Value;
use std::{
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr, slice,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE},
        Security::{IsValidSecurityDescriptor, SECURITY_ATTRIBUTES},
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, WriteFile,
        },
        System::{
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
                PIPE_REJECT_REMOTE_CLIENTS,
            },
            Threading::{INFINITE, WaitForSingleObject},
        },
    },
    core::w,
};

const LIMIT: usize = 12;
const MAX: usize = 4096; // Same bound as the signed standby sender.
#[derive(Default)]
struct Queue {
    status: Option<Value>,
    pending: Vec<Value>,
}
static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    status: None,
    pending: Vec::new(),
});

impl Queue {
    fn push(&mut self, worker: i32, bytes: &[u8]) -> i32 {
        if self.pending.len() >= LIMIT || worker <= 0 || bytes.len() > MAX {
            return 0;
        }
        let Ok(mut entry) = serde_json::from_slice::<Value>(bytes) else {
            return 0;
        };
        if entry["worker"] != worker
            || !entry["supportId"].is_string()
            || !entry["fingerprint"].is_string()
            || !entry["connected"].is_boolean()
            || !entry["publicIp"].is_string()
            || self.status.as_ref().is_some_and(|s| s["worker"] != worker)
        {
            return 0;
        }
        let request = !entry["socket"].is_null() || !entry["channel"].is_null();
        if request {
            self.pending.push(entry.clone())
        }
        // Never replay request material when polling for the most recent status.
        let Some(fields) = entry.as_object_mut() else {
            return 0;
        };
        for key in ["socket", "channel", "controllerIp"] {
            fields.remove(key);
        }
        self.status = Some(entry);
        if request { 2 } else { 1 }
    }
    fn drain(&mut self, dst: &mut [u8]) -> i32 {
        let Some(status) = self.status.as_ref() else {
            return 0;
        };
        let items = if self.pending.is_empty() {
            slice::from_ref(status)
        } else {
            self.pending.as_slice()
        };
        let Ok(bytes) = serde_json::to_vec(items) else {
            return -1;
        };
        if bytes.len() > dst.len() {
            return -1;
        }
        dst[..bytes.len()].copy_from_slice(&bytes);
        self.pending.clear();
        bytes.len() as i32
    }
}

/// # Safety
/// Caller holds the worker lock. Push borrows len initialized bytes and
/// drain borrows one exclusive output buffer until this call returns.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_standby_queue(
    action: i32,
    worker: i32,
    data: *mut u8,
    len: i32,
) -> i32 {
    let Ok(mut queue) = QUEUE.lock() else {
        return -2;
    };
    match action {
        0 => {
            *queue = Queue::default();
            0
        }
        1 => {
            if queue.status.is_none() {
                -1
            } else {
                queue.pending.len() as i32
            }
        }
        2 if !data.is_null() && (1..=MAX as i32).contains(&len) => {
            queue.push(worker, unsafe { slice::from_raw_parts(data, len as usize) })
        }
        3 if !data.is_null() && (1..=65536).contains(&len) => {
            queue.drain(unsafe { slice::from_raw_parts_mut(data, len as usize) })
        }
        _ => -2,
    }
}

type Target = extern "system" fn(u32) -> i32;
type Deliver = extern "system" fn(i32, *const u8, i32) -> i32;
fn handoff(pipe: HANDLE, stop: HANDLE, target: Target, deliver: Deliver) -> Option<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let send = |data: &[u8]| {
        let left = deadline.checked_duration_since(Instant::now())?.as_millis() as u32;
        (transfer(pipe, stop, left, false, |op| unsafe {
            WriteFile(pipe, data.as_ptr(), data.len() as u32, ptr::null_mut(), op)
        })? == data.len())
        .then_some(())
    };
    let mut pid = 0;
    if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == 0
        || pid == 0
        || pid > i32::MAX as u32
    {
        return None;
    }
    let id = target(pid);
    if id < 0 {
        return None;
    }
    send(&id.to_le_bytes())?;
    if id == 0 {
        return Some(());
    }
    let mut header = [0; 4];
    exact(pipe, stop, deadline, &mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    let mut packet = [0u8; MAX];
    if len == 0 || len > MAX {
        return None;
    }
    exact(pipe, stop, deadline, &mut packet[..len])?;
    if stopped(stop) {
        return None;
    }
    let accepted = deliver(id, packet.as_ptr(), len as i32) == 1;
    send(&[u8::from(accepted)])
}

/// # Safety
/// The service lends its original SYSTEM-only DACL, cancellation event and
/// callbacks for this entire call. No thread or borrowed address escapes it.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_standby_listen(
    sd: *mut std::ffi::c_void,
    stop: HANDLE,
    target: Target,
    deliver: Deliver,
) -> i32 {
    if sd.is_null() || stop.is_null() || unsafe { IsValidSecurityDescriptor(sd) } == 0 {
        return 87;
    }
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    while !stopped(stop) {
        let raw = unsafe {
            CreateNamedPipeW(
                w!(r"\\.\pipe\RemoteDebugger.Standby.v1"),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                0,
                0,
                &security,
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            unsafe {
                WaitForSingleObject(stop, 100);
            }
            continue;
        }
        let _owned = unsafe { OwnedHandle::from_raw_handle(raw) };
        if transfer(raw, stop, INFINITE, true, |op| unsafe {
            ConnectNamedPipe(raw, op)
        })
        .is_some()
            && !stopped(stop)
        {
            handoff(raw, stop, target, deliver);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handoff_is_bounded_and_never_replays_a_channel() {
        let mut q = Queue::default();
        let data=br#"{"worker":72,"fingerprint":"f","supportId":"test","publicIp":"","connected":true,"channel":"a","controllerIp":"local"}"#;
        assert_eq!(q.push(7, data), 0);
        for _ in 0..LIMIT {
            assert_eq!(q.push(72, data), 2);
        }
        assert_eq!(q.push(72, data), 0);
        assert_eq!(q.drain(&mut [0; 16]), -1);
        let mut out = [0; 65536];
        let n = q.drain(&mut out);
        let items: Vec<Value> = serde_json::from_slice(&out[..n as usize]).unwrap();
        assert_eq!(items.len(), LIMIT);
        assert_eq!(items[0]["channel"], "a");
        let n = q.drain(&mut out);
        let next: Vec<Value> = serde_json::from_slice(&out[..n as usize]).unwrap();
        assert_eq!(next.len(), 1);
        assert!(next[0].get("channel").is_none() && next[0].get("controllerIp").is_none());
    }
}
