//! One cursor for each authenticated bulk transfer. The host owns the
//! cancellable streams. Offsets and ACKs count bytes from the start of the file.
use sha2::{Digest, Sha256};
use std::io::Write;

const CHUNK: i64 = 256 * 1024;
const WINDOW: i64 = 8 * CHUNK;
const FLIGHT: i64 = 8;
const LIMIT: i64 = 16 * 1024 * 1024 * 1024;

#[derive(Default)]
#[repr(C)]
pub struct Cursor {
    at: i64,
    end: i64,
    acknowledged: i64,
    total: i64,
}

/// # Safety
/// Each non-null pointer borrows exactly 64 UTF-16 code units until return.
/// The sender (-1) may restart a stale partial file. A receiver must reject
/// any other nonzero offset before changing the partial file or its marker.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_transfer_resume(
    requested: i64,
    offered: i64,
    size: i64,
    previous: *const [u16; 64],
    current: *const [u16; 64],
) -> i64 {
    let Some(hash) = (unsafe { current.as_ref() }) else {
        return -1;
    };
    if !(0..=LIMIT).contains(&size)
        || !hash
            .iter()
            .all(|&c| c <= 127 && (c as u8).is_ascii_hexdigit())
    {
        return -1;
    }
    let offset = if (0..=size).contains(&requested) && unsafe { previous.as_ref() } == Some(hash) {
        requested
    } else {
        0
    };
    match offered {
        -1 => offset,
        0 => 0,
        n if n == offset => n,
        _ => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_transfer_start(cursor: &mut Cursor, offset: i64, total: i64) -> i32 {
    if !(0..=LIMIT).contains(&total) || !(0..=total).contains(&offset) {
        return 0;
    }
    *cursor = Cursor {
        at: offset,
        end: offset,
        acknowledged: offset,
        total,
    };
    FLIGHT as i32
}

// The host advances once per read/write pair, abandoning the cursor on any
// I/O error. Only a flushed window may be acknowledged and reported.
#[unsafe(no_mangle)]
pub extern "system" fn rd_transfer_next(cursor: &mut Cursor, boundary: &mut i64) -> i32 {
    *boundary = 0;
    if cursor.at == cursor.total {
        return 0;
    }
    if cursor.at == cursor.end {
        if cursor.at - cursor.acknowledged >= FLIGHT * WINDOW {
            return -1;
        }
        cursor.end = (cursor.at + WINDOW).min(cursor.total);
    }
    let count = (cursor.end - cursor.at).min(CHUNK);
    cursor.at += count;
    if cursor.at == cursor.end {
        *boundary = cursor.at;
    }
    count as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_transfer_ack(
    cursor: &mut Cursor,
    offset: i64,
    frame: &mut [u8; 15],
) -> i32 {
    let expected = (cursor.acknowledged + WINDOW).min(cursor.total);
    if offset != expected || offset > cursor.at || offset <= cursor.acknowledged {
        return 0;
    }
    // At most 11 decimal digits. The four-byte network-order prefix excludes itself.
    let mut body = &mut frame[4..];
    if write!(body, "{offset}").is_err() {
        return 0;
    }
    let size = 11 - body.len() as i32;
    frame[..4].copy_from_slice(&size.to_be_bytes());
    cursor.acknowledged = offset;
    size + 4
}

// Legacy JSON chunks may be retried but never splice an existing prefix.
#[unsafe(no_mangle)]
pub extern "system" fn rd_transfer_chunk(offset: i64, count: i32, written: i64, total: i64) -> i32 {
    if !(0..=LIMIT).contains(&total)
        || !(0..=total).contains(&written)
        || !(0..=total).contains(&offset)
        || !(0..=CHUNK).contains(&(count as i64))
        || i64::from(count) > total - offset
    {
        return -1;
    }
    if offset > written || offset < written && i64::from(count) > written - offset {
        return -2;
    }
    i32::from(offset < written)
}

pub struct Buffer {
    data: Box<[u8]>,
    digest: Sha256,
}

// The host borrows this fixed allocation only until the last I/O completes.
#[unsafe(no_mangle)]
pub extern "system" fn rd_transfer_buffer(data: &mut *mut u8, size: &mut i32) -> *mut Buffer {
    let mut buffer = Box::new(Buffer {
        data: vec![0; CHUNK as usize].into_boxed_slice(),
        digest: Sha256::new(),
    });
    *data = buffer.data.as_mut_ptr();
    *size = CHUNK as i32;
    Box::into_raw(buffer)
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_transfer_hash(
    buffer: &mut Buffer,
    count: i32,
    result: &mut [u8; 32],
) -> i32 {
    let Some(block) = buffer.data.get(..count as usize) else {
        return 0;
    };
    if block.is_empty() {
        result.copy_from_slice(&buffer.digest.finalize_reset());
    } else {
        buffer.digest.update(block);
    }
    1
}

/// # Safety
/// Return the unique allocation once, after releasing all borrowed views.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_transfer_close(buffer: *mut Buffer) {
    if !buffer.is_null() {
        unsafe { drop(Box::from_raw(buffer)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_can_only_resume_the_requested_matching_prefix() {
        let hash = [u16::from(b'A'); 64];
        let stale = [u16::from(b'B'); 64];
        let resume = |requested, offered, previous: &[u16; 64]| unsafe {
            rd_transfer_resume(requested, offered, 10, previous, &hash)
        };
        assert_eq!(resume(4, -1, &stale), 0);
        assert_eq!(resume(4, 0, &stale), 0);
        assert_eq!(resume(4, 4, &stale), -1);
        assert_eq!(resume(4, 4, &hash), 4);
        assert_eq!(resume(4, 5, &hash), -1);
        assert_eq!(resume(11, -1, &hash), 0);
    }

    #[test]
    fn resumed_offsets_are_cumulative_and_acknowledgements_are_ordered() {
        let mut c = Cursor::default();
        let mut ack = [0; 15];
        let mut boundary = 0;
        assert_eq!(rd_transfer_start(&mut c, 9, 9 + 9 * WINDOW + 2), 8);
        assert_eq!(rd_transfer_ack(&mut c, 9 + WINDOW, &mut ack), 0);
        for i in 1..=64 {
            assert_eq!(rd_transfer_next(&mut c, &mut boundary), CHUNK as i32);
            assert_eq!(boundary, if i % 8 == 0 { 9 + i * CHUNK } else { 0 });
        }
        assert_eq!(rd_transfer_next(&mut c, &mut boundary), -1);
        assert_eq!(rd_transfer_ack(&mut c, 9 + 2 * WINDOW, &mut ack), 0);
        assert_eq!(rd_transfer_ack(&mut c, 9 + WINDOW, &mut ack), 11);
        assert_eq!(&ack[..11], b"\0\0\0\x072097161");
        assert_eq!(rd_transfer_ack(&mut c, 9 + WINDOW, &mut ack), 0);
        assert_eq!(rd_transfer_next(&mut c, &mut boundary), CHUNK as i32);
        assert_eq!(rd_transfer_start(&mut c, LIMIT - 2, LIMIT), 8);
        assert_eq!(rd_transfer_next(&mut c, &mut boundary), 2);
        assert_eq!(boundary, LIMIT);
        assert_eq!(rd_transfer_ack(&mut c, LIMIT, &mut ack), 15);
        assert_eq!(&ack, b"\0\0\0\x0b17179869184");
        assert_eq!(rd_transfer_next(&mut c, &mut boundary), 0);
    }

    #[test]
    fn retries_require_a_complete_prefix_and_checked_lengths() {
        let mut c = Cursor::default();
        assert_eq!(rd_transfer_start(&mut c, 0, LIMIT + 1), 0);
        assert_eq!(rd_transfer_start(&mut c, 1, 0), 0);
        assert_eq!(rd_transfer_chunk(0, 3, 3, 7), 1);
        assert_eq!(rd_transfer_chunk(3, 4, 3, 7), 0);
        assert_eq!(rd_transfer_chunk(1, 4, 3, 7), -2);
        assert_eq!(rd_transfer_chunk(4, 3, 3, 7), -2);
        assert_eq!(rd_transfer_chunk(i64::MAX, 1, 3, 7), -1);
        assert_eq!(rd_transfer_chunk(0, CHUNK as i32 + 1, 0, LIMIT), -1);
    }
}
