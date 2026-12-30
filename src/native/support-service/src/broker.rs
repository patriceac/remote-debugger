//! Local-only support broker. The installed host supplies the provisioned DACL,
//! and typed job handlers. Peer identity comes from the kernel, never the wire.
use crate::wire::{Exchange, MAX_FRAME, respond};
use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr, thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::{IsValidSecurityDescriptor, SECURITY_ATTRIBUTES},
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
            WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS},
            Threading::{
                CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
            },
        },
    },
    core::w,
};

const MAX_CLIENTS: usize = 16;
const DEADLINE: Duration = Duration::from_secs(35);
type Client = extern "system" fn(HANDLE, u32, i64, u32, *const u16, *const u16);

pub(super) fn stopped(stop: HANDLE) -> bool {
    unsafe { WaitForSingleObject(stop, 0) != WAIT_TIMEOUT }
}

// The low bit suppresses completion packets for our own I/O when the host
// has associated a borrowed stream with its thread pool. On timeout, drain
// cancellation before the OVERLAPPED or its buffer can leave the stack.
pub(super) fn transfer(
    pipe: HANDLE,
    stop: HANDLE,
    wait: u32,
    connect: bool,
    start: impl FnOnce(*mut OVERLAPPED) -> i32,
) -> Option<usize> {
    unsafe {
        let event = CreateEventW(ptr::null(), 1, 0, ptr::null());
        if event.is_null() {
            return None;
        }
        let _owned = OwnedHandle::from_raw_handle(event);
        let mut op = OVERLAPPED {
            hEvent: event.map_addr(|addr| addr | 1),
            ..Default::default()
        };
        let mut n = 0;
        if start(&mut op) == 0 {
            match GetLastError() {
                ERROR_PIPE_CONNECTED if connect => return Some(0),
                ERROR_IO_PENDING => {}
                _ => return None,
            }
            if WaitForMultipleObjects(2, [stop, event].as_ptr(), 0, wait) != WAIT_OBJECT_0 + 1 {
                CancelIoEx(pipe, &op);
                GetOverlappedResult(pipe, &op, &mut n, 1);
                return None;
            }
        }
        (GetOverlappedResult(pipe, &op, &mut n, 1) != 0).then_some(n as usize)
    }
}

pub(super) fn exact(
    pipe: HANDLE,
    stop: HANDLE,
    deadline: Instant,
    mut data: &mut [u8],
) -> Option<()> {
    while !data.is_empty() {
        let left = deadline.checked_duration_since(Instant::now())?.as_millis() as u32;
        let n = transfer(pipe, stop, left, false, |op| unsafe {
            ReadFile(
                pipe,
                data.as_mut_ptr(),
                data.len() as u32,
                ptr::null_mut(),
                op,
            )
        })?;
        if n == 0 {
            return None;
        }
        data = data.get_mut(n..)?;
    }
    Some(())
}

pub(super) fn reply(pipe: HANDLE, stop: HANDLE, data: &[u8], wait: u32) -> bool {
    if !(1..=MAX_FRAME).contains(&data.len()) {
        return false;
    }
    let mut frame = Vec::with_capacity(data.len() + 4);
    frame.extend_from_slice(&(data.len() as u32).to_be_bytes());
    frame.extend_from_slice(data);
    transfer(pipe, stop, wait, false, |op| unsafe {
        WriteFile(
            pipe,
            frame.as_ptr(),
            frame.len() as u32,
            ptr::null_mut(),
            op,
        )
    }) == Some(frame.len())
}

/// # Safety
/// Both handles are borrowed until return. Exchange handles a single bounded
/// request, returning a pinned response until the next invocation or return.
/// The host can promote an approved connection to refresh-only mode once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_broker_serve(pipe: HANDLE, stop: HANDLE, exchange: Exchange) {
    let mut data = Vec::new();
    let mut lease = false;
    while !stopped(stop) {
        let mut header = [0; 4];
        // An idle lease lives as long as its client. Once a frame starts,
        // use the ordinary deadline so a partial frame cannot pin a worker.
        if lease
            && transfer(pipe, stop, INFINITE, false, |op| unsafe {
                ReadFile(pipe, header.as_mut_ptr(), 1, ptr::null_mut(), op)
            }) != Some(1)
        {
            break;
        }
        let until = Instant::now() + DEADLINE;
        if exact(pipe, stop, until, &mut header[usize::from(lease)..]).is_none() {
            break;
        }
        let n = u32::from_be_bytes(header) as usize;
        let valid = (1..=MAX_FRAME).contains(&n);
        if valid {
            data.resize(n, 0);
            if exact(pipe, stop, until, &mut data).is_none() {
                break;
            }
        }
        if stopped(stop) {
            break;
        }
        let body = if valid { &data[..] } else { &[] };
        let Some((bytes, more)) = (unsafe { respond(body, &mut lease, exchange) }) else {
            break;
        };
        if !reply(pipe, stop, &bytes, 35000) || !more {
            break;
        }
    }
}

// The service lends the name, original DACL and stop event for the whole loop.
// Each handler verifies its own peer. None requests a retry delay after close.
pub(super) fn listen_single(
    name: *const u16,
    sd: *mut std::ffi::c_void,
    stop: HANDLE,
    retry_ms: u32,
    mut handle: impl FnMut(&OwnedHandle) -> Option<()>,
) -> i32 {
    if name.is_null()
        || sd.is_null()
        || stop.is_null()
        || unsafe { IsValidSecurityDescriptor(sd) } == 0
    {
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
                name,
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
                WaitForSingleObject(stop, retry_ms);
            }
            continue;
        }
        let pipe = unsafe { OwnedHandle::from_raw_handle(raw) };
        if transfer(raw, stop, INFINITE, true, |op| unsafe {
            ConnectNamedPipe(raw, op)
        })
        .is_some()
            && !stopped(stop)
            && handle(&pipe).is_none()
        {
            drop(pipe);
            unsafe {
                WaitForSingleObject(stop, retry_ms);
            }
        }
    }
    0
}

fn listen(
    name: *const u16,
    sd: *mut std::ffi::c_void,
    stop: HANDLE,
    ready: HANDLE,
    client: Client,
) -> io::Result<()> {
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as _,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    thread::scope(|scope| {
        let mut workers: Vec<thread::ScopedJoinHandle<'_, ()>> = Vec::new();
        let mut first = true;
        while !stopped(stop) {
            workers.retain(|w| !w.is_finished());
            if workers.len() == MAX_CLIENTS {
                unsafe {
                    WaitForSingleObject(stop, 20);
                }
                continue;
            }
            let raw = unsafe {
                CreateNamedPipeW(
                    name,
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_REJECT_REMOTE_CLIENTS,
                    MAX_CLIENTS as u32,
                    0,
                    0,
                    0,
                    &security,
                )
            };
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let pipe = unsafe { OwnedHandle::from_raw_handle(raw) };
            if first {
                if unsafe { SetEvent(ready) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                first = false;
            }
            if transfer(raw, stop, INFINITE, true, |op| unsafe {
                ConnectNamedPipe(raw, op)
            })
            .is_none()
            {
                if stopped(stop) {
                    break;
                }
                // A local client can disappear before ConnectNamedPipe.
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            if stopped(stop) {
                break;
            }
            workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                if let Some(peer) = crate::peer::Peer::verify(&pipe) {
                    // Retain the process handle for the entire connection.
                    client(
                        pipe.as_raw_handle(),
                        peer.pid,
                        peer.ticks,
                        peer.session,
                        peer.sid.as_ptr(),
                        peer.image.as_ptr(),
                    );
                }
            })?);
        }
        Ok(())
    })
}

/// # Safety
/// Called only from the installed service. The host pins its self-relative
/// descriptor, stop/ready events and client delegate for this blocking call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_broker_listen(
    sd: *mut std::ffi::c_void,
    stop: HANDLE,
    ready: HANDLE,
    client: Client,
) -> i32 {
    if sd.is_null()
        || stop.is_null()
        || ready.is_null()
        || unsafe { IsValidSecurityDescriptor(sd) } == 0
    {
        return 87;
    }
    listen(
        w!(r"\\.\pipe\RemoteDebugger.Support.v1"),
        sd,
        stop,
        ready,
        client,
    )
    .map_or_else(|e| e.raw_os_error().unwrap_or(1), |_| 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_transport_frames_and_cancels_pending_read() {
        use std::{
            fs::OpenOptions,
            io::{Read, Write},
            sync::atomic::{AtomicUsize, Ordering},
        };
        use windows_sys::Win32::Security::{InitializeSecurityDescriptor, SECURITY_DESCRIPTOR};
        static STOP: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn answer(
            call: &crate::wire::Call,
            reply: &mut *const u8,
            flags: &mut u32,
        ) -> i32 {
            if call.flags == 0 {
                *flags = 2;
            }
            *reply = b"{}".as_ptr();
            2
        }
        extern "system" fn serve_client(
            pipe: HANDLE,
            pid: u32,
            ticks: i64,
            _: u32,
            sid: *const u16,
            image: *const u16,
        ) {
            if pid != std::process::id() || ticks <= 0 || sid.is_null() || image.is_null() {
                return;
            }
            unsafe { rd_broker_serve(pipe, STOP.load(Ordering::Relaxed) as HANDLE, answer) }
        }
        unsafe {
            let stop = OwnedHandle::from_raw_handle(CreateEventW(ptr::null(), 1, 0, ptr::null()));
            let ready = OwnedHandle::from_raw_handle(CreateEventW(ptr::null(), 1, 0, ptr::null()));
            STOP.store(stop.as_raw_handle() as usize, Ordering::Relaxed);
            let name = format!(
                r"\\.\pipe\rd-unit-{}-{:p}",
                std::process::id(),
                ready.as_raw_handle()
            );
            let mut sd = SECURITY_DESCRIPTOR::default();
            assert_ne!(InitializeSecurityDescriptor((&raw mut sd).cast(), 1), 0);
            let path: Vec<u16> = name.encode_utf16().chain([0]).collect();
            thread::scope(|scope| {
                let s = &stop;
                let r = &ready;
                let addr = (&raw mut sd) as usize;
                let listener = scope.spawn(move || {
                    listen(
                        path.as_ptr(),
                        addr as _,
                        s.as_raw_handle(),
                        r.as_raw_handle(),
                        serve_client,
                    )
                });
                struct StopOnExit(HANDLE);
                impl Drop for StopOnExit {
                    fn drop(&mut self) {
                        unsafe {
                            SetEvent(self.0);
                        }
                    }
                }
                let guard = StopOnExit(stop.as_raw_handle());
                assert_eq!(
                    WaitForSingleObject(ready.as_raw_handle(), 3000),
                    WAIT_OBJECT_0
                );
                let mut file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(name)
                    .unwrap();
                for op in [
                    "maintenance.open",
                    "maintenance.command",
                    "maintenance.command",
                ] {
                    let frame =
                        serde_json::json!({"id":"test","operation":op,"args":{}}).to_string();
                    file.write_all(&(frame.len() as u32).to_be_bytes()).unwrap();
                    file.write_all(frame.as_bytes()).unwrap();
                    let mut len = [0; 4];
                    file.read_exact(&mut len).unwrap();
                    let mut out = vec![0; u32::from_be_bytes(len) as usize];
                    file.read_exact(&mut out).unwrap();
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
                        serde_json::json!({"id":"test","ok":true,"data":{},"error":null,"message":null,"keepAlive":false})
                    );
                }
                file.write_all(&[0, 0]).unwrap();
                drop(guard);
                listener.join().unwrap().unwrap();
            });
        }
    }
}
