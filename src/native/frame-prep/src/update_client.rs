//! Relay one machine update challenge through the authenticated controller.
use crate::pipe_io::{read_frame, reply, stopped};
use serde::Deserialize;
use std::{
    fs::File,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    slice,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, HANDLE, WAIT_TIMEOUT},
    Storage::FileSystem::{FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT},
    System::{Pipes::GetNamedPipeServerProcessId, Threading::WaitForSingleObject},
};

pub(crate) fn connect(name: &str, stop: HANDLE) -> Result<File, i32> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut options = File::options();
    options
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .security_qos_flags(SECURITY_IDENTIFICATION | SECURITY_SQOS_PRESENT);
    while !stopped(stop) {
        if Instant::now() >= deadline {
            return Err(-2);
        }
        match options.open(name) {
            Ok(pipe) => return Ok(pipe),
            Err(e) => match e.raw_os_error().map(|n| n as u32) {
                Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY) => {}
                _ => return Err(0),
            },
        }
        let left = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u32;
        if unsafe { WaitForSingleObject(stop, left.clamp(1, 25)) } != WAIT_TIMEOUT {
            break;
        }
    }
    Err(0)
}

fn valid_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn check_response(body: &[u8], nonce: &str) -> Result<(), i32> {
    #[derive(Deserialize)]
    struct Response {
        // The host deserializes case-insensitively. Reject duplicate spellings.
        #[serde(alias = "Id", alias = "ID", alias = "iD")]
        id: String,
    }
    let response: Response = serde_json::from_slice(body).map_err(|_| 0)?;
    (response.id == nonce).then_some(()).ok_or(-3)
}

/// # Safety
/// The caller lends a cancellation event, len readable bytes and synchronous
/// callbacks for this call. The proof callback writes at most its capacity.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_update_check_request(
    stop: HANDLE,
    binary: *const u8,
    len: i32,
    verify: extern "system" fn(i32) -> i32,
    prove: extern "system" fn(*const u8, i32, *mut u8, i32) -> i32,
    receive: extern "system" fn(*const u8, i32) -> i32,
) -> i32 {
    if stop.is_null() || binary.is_null() || len != 64 {
        return 0;
    }
    let Ok(binary) = str::from_utf8(unsafe { slice::from_raw_parts(binary, len as usize) }) else {
        return 0;
    };
    if !valid_id(binary) {
        return 0;
    }
    let file = match connect(r"\\.\pipe\RemoteDebugger.UpdateCheck.v1", stop) {
        Ok(file) => file,
        Err(code) => return code,
    };
    let response = exchange(
        &file,
        stop,
        binary,
        |pid| verify(pid) == 1,
        |nonce| {
            let mut buffer = [0; 256];
            let size = prove(
                nonce.as_ptr(),
                nonce.len() as i32,
                buffer.as_mut_ptr(),
                buffer.len() as i32,
            );
            if !(1..=buffer.len() as i32).contains(&size) {
                return None;
            }
            str::from_utf8(&buffer[..size as usize])
                .ok()
                .map(str::to_owned)
        },
    );
    match response {
        Ok(body) => i32::from(receive(body.as_ptr(), body.len() as i32) == 1),
        Err(code) => code,
    }
}

pub(crate) fn exchange(
    file: &File,
    stop: HANDLE,
    binary: &str,
    verify: impl FnOnce(i32) -> bool,
    prove: impl FnOnce(&str) -> Option<String>,
) -> Result<Vec<u8>, i32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let pipe = file.as_raw_handle();
    let mut pid = 0;
    if unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) } == 0
        || !(1..=i32::MAX as u32).contains(&pid)
        || !verify(pid as i32)
        || stopped(stop)
    {
        return Err(0);
    }
    let nonce = read_frame(pipe, stop, deadline)
        .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
        .filter(|value| valid_id(value))
        .ok_or(0)?;
    if stopped(stop) || Instant::now() >= deadline {
        return Err(0);
    }
    let proof = prove(&nonce).ok_or(0)?;
    let request = serde_json::json!({"proof": proof, "binary": binary}).to_string();
    let left = deadline.checked_duration_since(Instant::now()).ok_or(0)?;
    if stopped(stop) || !reply(pipe, stop, request.as_bytes(), left.as_millis() as u32) {
        return Err(0);
    }
    let body = read_frame(pipe, stop, deadline).ok_or(0)?;
    check_response(&body, &nonce)?;
    (!stopped(stop) && Instant::now() < deadline)
        .then_some(body)
        .ok_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_must_identify_the_exact_challenge_once() {
        let nonce = "A".repeat(64);
        let body = format!(r#"{{"id":"{nonce}","ok":true}}"#);
        assert_eq!(check_response(body.as_bytes(), &nonce), Ok(()));
        assert_eq!(
            check_response(body.as_bytes(), &nonce.to_lowercase()),
            Err(-3)
        );
        let duplicate = format!(r#"{{"id":"{nonce}","Id":"other"}}"#);
        assert_eq!(check_response(duplicate.as_bytes(), &nonce), Err(0));
    }
}
