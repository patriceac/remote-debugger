//! Local-only support broker. The installed host supplies the provisioned DACL,
//! and typed job handlers. Peer identity comes from the kernel, never the wire.
use crate::pipe_io::MAX_FRAME;
pub(super) use crate::pipe_io::{exact, reply, stopped, transfer};
use std::{
    io,
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    Security::{IsValidSecurityDescriptor, SECURITY_ATTRIBUTES},
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
    },
    System::{
        Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS},
        Threading::{INFINITE, SetEvent, WaitForSingleObject},
    },
};

const MAX_CLIENTS: usize = 16;
const DEADLINE: Duration = Duration::from_secs(35);

pub(super) fn pump(
    pipe: HANDLE,
    stop: HANDLE,
    mut respond: impl FnMut(&[u8], &mut bool) -> Option<(Vec<u8>, bool)>,
) {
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
        let Some((bytes, more)) = respond(body, &mut lease) else {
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

pub(super) fn listen(
    name: *const u16,
    sd: *mut std::ffi::c_void,
    stop: HANDLE,
    ready: HANDLE,
    client: impl Fn(&OwnedHandle, &crate::peer::Peer) + Sync,
) -> io::Result<()> {
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as _,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    thread::scope(|scope| {
        let client = &client;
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
                    PIPE_ACCESS_DUPLEX
                        | FILE_FLAG_OVERLAPPED
                        | if first {
                            FILE_FLAG_FIRST_PIPE_INSTANCE
                        } else {
                            0
                        },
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
                    client(&pipe, &peer);
                }
            })?);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_transport_frames_and_cancels_pending_read() {
        use std::{
            fs::OpenOptions,
            io::{Read, Write},
            os::windows::io::AsRawHandle,
        };
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0,
            Security::{InitializeSecurityDescriptor, SECURITY_DESCRIPTOR},
            System::Threading::CreateEventW,
        };
        unsafe {
            let stop = OwnedHandle::from_raw_handle(CreateEventW(ptr::null(), 1, 0, ptr::null()));
            let ready = OwnedHandle::from_raw_handle(CreateEventW(ptr::null(), 1, 0, ptr::null()));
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
                        |pipe, peer| {
                            assert_eq!(peer.pid, std::process::id());
                            assert!(peer.alive() && peer.ticks > 0 && peer.caller().is_some());
                            pump(pipe.as_raw_handle(), s.as_raw_handle(), |bytes, lease| {
                                crate::wire::respond(
                                    bytes,
                                    lease,
                                    crate::dispatch::Access::Desktop,
                                    |_, _, _| Ok(serde_json::json!({})),
                                )
                            });
                        },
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
                for (op, args, allowed) in [
                    ("maintenance.open", serde_json::json!({}), true),
                    ("maintenance.command", serde_json::json!({}), false),
                    (
                        "maintenance.command",
                        serde_json::json!({
                            "file":"app","arguments":["--support-refresh-launch","signal"]
                        }),
                        true,
                    ),
                ] {
                    let frame =
                        serde_json::json!({"id":"0123456789abcdef0123456789abcdef","operation":op,"args":args}).to_string();
                    file.write_all(&(frame.len() as u32).to_be_bytes()).unwrap();
                    file.write_all(frame.as_bytes()).unwrap();
                    let mut len = [0; 4];
                    file.read_exact(&mut len).unwrap();
                    let mut out = vec![0; u32::from_be_bytes(len) as usize];
                    file.read_exact(&mut out).unwrap();
                    if !allowed {
                        let reply: serde_json::Value = serde_json::from_slice(&out).unwrap();
                        assert_eq!(reply["error"], "maintenance_invalid_request");
                        assert_eq!(reply["ok"], false);
                        continue;
                    }
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
                        serde_json::json!({"id":"0123456789abcdef0123456789abcdef","ok":true,"data":{},"error":null,"message":null,"keepAlive":false})
                    );
                }
                file.write_all(&[0, 0]).unwrap();
                drop(guard);
                listener.join().unwrap().unwrap();
            });
        }
    }
}
