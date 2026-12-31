//! Windows pairing handles. All buffers are borrowed for one synchronous
//! call. The secret, round state and confirmation key remain scoped to a
//! single exchange. No grant is issued by these functions.
use rd_controller::pairing::{Exchange, Gate};
use std::{ptr, slice, str, sync::Mutex};

unsafe fn bytes<'a>(input: *const u8, len: i32) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if input.is_null() || !(1..=4 * 1024 * 1024).contains(&len) {
        return None;
    }
    Some(unsafe { slice::from_raw_parts(input, len as usize) })
}

unsafe fn emit(output: *mut u8, capacity: i32, data: &[u8]) -> i32 {
    if output.is_null() || capacity < 0 || data.len() > capacity as usize {
        return -1;
    }
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), output, data.len()) }
    data.len() as i32
}

/// # Safety
/// Input contains the ASCII certificate hash, image hash and pairing secret.
/// The caller owns the returned handle until rd_pair_close.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_pair_open(
    agent: i32,
    input: *const u8,
    len: i32,
) -> *mut Mutex<Exchange> {
    let Some(data) = (unsafe { bytes(input, len) }) else {
        return ptr::null_mut();
    };
    if !matches!(agent, 0 | 1) || !matches!(len, 134 | 192) || !data.is_ascii() {
        return ptr::null_mut();
    }
    let Ok(data) = str::from_utf8(data) else {
        return ptr::null_mut();
    };
    match Exchange::new(agent == 1, &data[128..], &data[..64], &data[64..128]) {
        Ok(exchange) => Box::into_raw(Box::new(Mutex::new(exchange))),
        Err(_) => ptr::null_mut(),
    }
}

/// # Safety
/// Handle stays alive throughout the call. Input and output have the indicated
/// sizes and do not overlap. Positive rounds send, negative rounds receive.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_pair_step(
    handle: *const Mutex<Exchange>,
    op: i32,
    input: *const u8,
    len: i32,
    output: *mut u8,
    capacity: i32,
) -> i32 {
    let Some(handle) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Ok(mut exchange) = handle.lock() else {
        return -1;
    };
    let Some(data) = (unsafe { bytes(input, len) }) else {
        return -1;
    };
    match op {
        1..=3 => match exchange
            .round(op as u8)
            .and_then(|message| serde_json::to_vec(&message).map_err(Into::into))
        {
            Ok(json) => unsafe { emit(output, capacity, &json) },
            Err(_) => -1,
        },
        -3..=-1 => {
            if len > 16_384 {
                return -1;
            }
            let Ok(value) = serde_json::from_slice(data) else {
                return -1;
            };
            match exchange.receive((-op) as u8, value) {
                Ok(()) => 0,
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => -1,
                Err(_) => -2,
            }
        }
        4 => {
            let Ok(token) = str::from_utf8(data) else {
                return -1;
            };
            match exchange.proof(token) {
                Ok(proof) => unsafe { emit(output, capacity, proof.as_bytes()) },
                Err(_) => -2,
            }
        }
        -4 if data.len() >= 64 => {
            let (proof, token) = data.split_at(64);
            let (Ok(proof), Ok(token)) = (str::from_utf8(proof), str::from_utf8(token)) else {
                return -1;
            };
            i32::from(exchange.verify(proof, token).is_ok())
        }
        _ => -1,
    }
}

/// # Safety
/// Called once after all borrowed operations on this exchange have ended.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_pair_close(handle: *mut Mutex<Exchange>) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle)) }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_pair_gate_open() -> *mut Mutex<Gate> {
    Box::into_raw(Box::default())
}

/// # Safety
/// A live gate, an optional borrowed UTF-8 input and a separate 64-byte
/// result buffer. No pointer is retained across calls.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_pair_gate_step(
    handle: *const Mutex<Gate>,
    op: i32,
    now: i64,
    input: *const u8,
    len: i32,
    output: *mut u8,
    expires: &mut i64,
) -> i32 {
    let Some(handle) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Ok(mut gate) = handle.lock() else {
        return -1;
    };
    let Some(data) = (unsafe { bytes(input, len) }) else {
        return -1;
    };
    let Ok(text) = str::from_utf8(data) else {
        return -1;
    };
    *expires = 0;
    let value = match op {
        0 | 1 => {
            if op == 1 {
                gate.open(now);
            }
            let (visible, deadline) = gate.current(now);
            *expires = deadline;
            visible
        }
        2 => return i32::from(gate.open_private(now, (!text.is_empty()).then_some(text))),
        3 => {
            gate.close();
            None
        }
        4 => gate.reserve(now),
        5 => return i32::from(gate.complete(now, text)),
        6 => return i32::from(gate.reserve(now).is_some() && gate.complete(now, text)),
        _ => return -1,
    };
    match value {
        Some(code) => unsafe { emit(output, 64, code.as_bytes()) },
        None => 0,
    }
}

/// # Safety
/// Called once after all borrows of this gate have ended.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_pair_gate_close(handle: *mut Mutex<Gate>) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle)) }
    }
}
