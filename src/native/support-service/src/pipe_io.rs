//! Bounded, cancellable transfers for Windows named pipes.
use std::{
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Storage::FileSystem::{ReadFile, WriteFile},
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Threading::{CreateEventW, WaitForMultipleObjects, WaitForSingleObject},
    },
};

pub(super) const MAX_FRAME: usize = 4 * 1024 * 1024;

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

pub(super) fn read_frame(pipe: HANDLE, stop: HANDLE, deadline: Instant) -> Option<Vec<u8>> {
    let mut header = [0; 4];
    exact(pipe, stop, deadline, &mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if !(1..=MAX_FRAME).contains(&len) {
        return None;
    }
    let mut body = vec![0; len];
    exact(pipe, stop, deadline, &mut body)?;
    Some(body)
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
