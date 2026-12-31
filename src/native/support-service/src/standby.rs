//! Single-instance standby handoff. The host verifies the exact SCM service
//! and checks the live worker under the same lock used at replacement.
use super::broker::{exact, listen_single, stopped, transfer};
use serde_json::Value;
use std::{
    io,
    os::windows::io::AsRawHandle,
    ptr,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::HANDLE, Storage::FileSystem::WriteFile,
        System::Pipes::GetNamedPipeClientProcessId,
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
    fn drain(&mut self) -> Option<Value> {
        let status = self.status.as_ref()?;
        Some(Value::Array(if self.pending.is_empty() {
            vec![status.clone()]
        } else {
            std::mem::take(&mut self.pending)
        }))
    }
}

pub fn pending_deliveries() -> i32 {
    QUEUE.lock().map_or(-2, |queue| {
        if queue.status.is_none() {
            -1
        } else {
            queue.pending.len() as i32
        }
    })
}

pub fn reset_deliveries() {
    if let Ok(mut queue) = QUEUE.lock() {
        *queue = Queue::default();
    }
}

pub fn push_delivery(worker: u32, body: &[u8]) -> io::Result<bool> {
    let mut queue = QUEUE.lock().map_err(|_| io::ErrorKind::Other)?;
    match queue.push(worker as i32, body) {
        1 => Ok(false),
        2 => Ok(true),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

pub fn drain_deliveries() -> io::Result<Option<Value>> {
    let mut queue = QUEUE.lock().map_err(|_| io::ErrorKind::Other)?;
    Ok(queue.drain())
}

fn handoff(pipe: HANDLE, stop: HANDLE, host: &dyn crate::Host) -> Option<()> {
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
    let id = i32::try_from(host.standby_target(pid).ok()?).ok()?;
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
    let accepted = host
        .standby_delivery(id as u32, &packet[..len])
        .unwrap_or(false);
    send(&[u8::from(accepted)])
}

pub(super) fn listen(sd: *mut std::ffi::c_void, stop: HANDLE, host: &dyn crate::Host) -> i32 {
    listen_single(
        w!(r"\\.\pipe\RemoteDebugger.Standby.v1"),
        sd,
        stop,
        100,
        |pipe| {
            handoff(pipe.as_raw_handle(), stop, host);
            Some(())
        },
    )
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
        let items = q.drain().unwrap();
        assert_eq!(items.as_array().unwrap().len(), LIMIT);
        assert_eq!(items[0]["channel"], "a");
        let next = q.drain().unwrap();
        assert_eq!(next.as_array().unwrap().len(), 1);
        assert!(next[0].get("channel").is_none() && next[0].get("controllerIp").is_none());
    }
}
