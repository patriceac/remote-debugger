//! Text-only clipboard for a single authorized interactive desktop. A new
//! session records the current Windows sequence without opening the clipboard.
use rand_core::{OsRng, RngCore};
use std::{ptr, slice};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{DataExchange::*, Memory::*},
    UI::WindowsAndMessaging::*,
};

const TEXT: u32 = 13; // CF_UNICODETEXT
const LIMIT: usize = 512 * 1024;
const WORK: u32 = WM_APP + 1;
const STOP: u32 = WM_APP + 2;

#[derive(Default)]
pub struct Session {
    id: [u16; 32],
    baseline: u32,
    applied: i64,
    version: i64,
    latest: Vec<u16>,
}

impl Session {
    fn new(baseline: u32) -> Option<Self> {
        let mut bytes = [0u8; 16];
        OsRng.try_fill_bytes(&mut bytes).ok()?;
        // Keep the existing lowercase, unhyphenated UUIDv4 wire format.
        bytes[6] = (bytes[6] & 15) | 0x40;
        bytes[8] = (bytes[8] & 63) | 0x80;
        let hex = b"0123456789abcdef";
        let mut id = [0u16; 32];
        for (pair, b) in id.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
            pair[0] = hex[(b >> 4) as usize] as u16;
            pair[1] = hex[(b & 15) as usize] as u16;
        }
        Some(Self {
            id,
            baseline,
            ..Self::default()
        })
    }

    fn capture(&mut self, sequence: u32, observed: u32, text: Option<&[u16]>) -> bool {
        if sequence == self.baseline || sequence != observed {
            return false;
        }
        self.baseline = sequence;
        let Some(text) = text.filter(|v| valid(v)) else {
            return false;
        };
        let Some(version) = self.version.checked_add(1) else {
            return false;
        };
        self.latest = text.to_vec();
        self.version = version;
        true
    }

    fn suppress(&mut self, version: i64, sequence: u32) {
        self.applied = version;
        self.baseline = sequence;
    }
}

fn valid(text: &[u16]) -> bool {
    text.len() <= LIMIT
        && !text.contains(&0)
        && char::decode_utf16(text.iter().copied()).all(|c| c.is_ok())
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_clipboard_begin(id: &mut *const u16) -> *mut Session {
    *id = ptr::null();
    let Some(session) = Session::new(unsafe { GetClipboardSequenceNumber() }) else {
        return ptr::null_mut();
    };
    let session = Box::new(session);
    *id = session.id.as_ptr();
    Box::into_raw(session)
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_clipboard_matches(session: &Session, id: &[u16; 32]) -> i32 {
    i32::from(session.id == *id)
}

/// # Safety
/// The host returns the owned session once, under its desktop session lock.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_clipboard_end(session: *mut Session) {
    if !session.is_null() {
        unsafe { drop(Box::from_raw(session)) };
    }
}

// The host copies this UTF-16 view before releasing the session lock.
#[unsafe(no_mangle)]
pub extern "system" fn rd_clipboard_read(
    session: &Session,
    after: i64,
    data: &mut *const u16,
    len: &mut i32,
) -> i64 {
    *data = ptr::null();
    *len = 0;
    if session.version <= after || session.version == 0 {
        return 0;
    }
    *data = session.latest.as_ptr();
    *len = session.latest.len() as i32;
    session.version
}

struct Open;
impl Open {
    fn acquire(hwnd: HWND) -> Option<Self> {
        if hwnd.is_null() || unsafe { OpenClipboard(hwnd) } == 0 {
            return None;
        }
        Some(Self)
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_clipboard_changed(session: &mut Session, hwnd: HWND) -> i32 {
    let sequence = unsafe { GetClipboardSequenceNumber() };
    if sequence == session.baseline {
        return 0;
    }
    let Some(_open) = Open::acquire(hwnd) else {
        return 0;
    };
    unsafe {
        if GetClipboardSequenceNumber() != sequence {
            return 0;
        }
        if GetClipboardOwner() == hwnd || IsClipboardFormatAvailable(TEXT) == 0 {
            session.baseline = sequence;
            return 0;
        }
        let handle = GetClipboardData(TEXT);
        if handle.is_null() {
            return 0;
        }
        let count = (GlobalSize(handle) / 2).min(LIMIT + 1);
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            return 0;
        }
        let units = slice::from_raw_parts(data, count);
        let text = units.iter().position(|&x| x == 0).map(|end| &units[..end]);
        let changed = session.capture(sequence, GetClipboardSequenceNumber(), text);
        GlobalUnlock(handle);
        i32::from(changed)
    }
}

/// # Safety
/// The host holds the session lock and lends a pinned UTF-16 string. A zero
/// length clears the clipboard. Versioning advances only after a successful write.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_clipboard_apply(
    session: &mut Session,
    hwnd: HWND,
    version: i64,
    data: *const u16,
    len: i32,
    attempt: u32,
) -> i32 {
    if version <= session.applied {
        return 0;
    }
    if !(0..=LIMIT as i32).contains(&len) || data.is_null() {
        return -1;
    }
    let text = unsafe { slice::from_raw_parts(data, len as usize) };
    if !valid(text) {
        return -1;
    }
    let Some(_open) = Open::acquire(hwnd) else {
        // Return a delay to the host. A retry must reacquire authorization
        // and can be cancelled while waiting without holding the gate.
        return if attempt < 10 { 100 } else { -2 };
    };
    unsafe {
        if text.is_empty() {
            if EmptyClipboard() == 0 {
                return -3;
            }
        } else {
            let handle = GlobalAlloc(GMEM_MOVEABLE, (text.len() + 1) * 2);
            if handle.is_null() {
                return -3;
            }
            let target = GlobalLock(handle).cast::<u16>();
            if target.is_null() {
                GlobalFree(handle);
                return -3;
            }
            ptr::copy_nonoverlapping(text.as_ptr(), target, text.len());
            *target.add(text.len()) = 0;
            GlobalUnlock(handle);
            if EmptyClipboard() == 0 || SetClipboardData(TEXT, handle).is_null() {
                GlobalFree(handle);
                return -3;
            }
        }
        // Sample before CloseClipboard so a concurrent local copy cannot be suppressed.
        session.suppress(version, GetClipboardSequenceNumber());
    }
    1
}

// The listener lives on one dedicated STA. Wake messages contain no pointers
// or data. Only the authenticated host can enqueue an action or read a payload.
#[unsafe(no_mangle)]
pub extern "system" fn rd_clipboard_window() -> HWND {
    unsafe {
        let hwnd = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        );
        if !hwnd.is_null() && AddClipboardFormatListener(hwnd) == 0 {
            DestroyWindow(hwnd);
            return ptr::null_mut();
        }
        hwnd
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_clipboard_run(hwnd: HWND, dispatch: extern "system" fn(i32) -> i32) {
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            if msg.hwnd == hwnd {
                match msg.message {
                    WM_CLIPBOARDUPDATE | WORK => {
                        if dispatch(i32::from(msg.message == WM_CLIPBOARDUPDATE)) == 0 {
                            break;
                        }
                        continue;
                    }
                    STOP => break,
                    _ => {}
                }
            }
            DispatchMessageW(&msg);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_clipboard_post(hwnd: HWND, stop: i32) -> i32 {
    unsafe { PostMessageW(hwnd, if stop != 0 { STOP } else { WORK }, 0, 0) }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_clipboard_destroy(hwnd: HWND) {
    unsafe {
        RemoveClipboardFormatListener(hwnd);
        DestroyWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_baselines_exclude_old_copies_echo_and_racing_updates() {
        let mut session = Session::new(100).unwrap();
        let copy: Vec<_> = "new copy ☃🙂".encode_utf16().collect();
        let mut data = ptr::null();
        let mut len = 0;
        assert!(!session.capture(100, 100, Some(&copy)));
        assert_eq!(rd_clipboard_read(&session, -1, &mut data, &mut len), 0);
        assert!(!session.capture(101, 102, Some(&copy)));
        assert!(session.capture(102, 102, Some(&copy)));
        assert_eq!(rd_clipboard_read(&session, 0, &mut data, &mut len), 1);
        assert_eq!(unsafe { slice::from_raw_parts(data, len as usize) }, copy);
        assert_eq!(rd_clipboard_read(&session, 1, &mut data, &mut len), 0);
        session.suppress(9, 103);
        assert!(!session.capture(103, 103, Some(&copy)));
        // A replay must never try opening the Windows clipboard.
        assert_eq!(
            unsafe { rd_clipboard_apply(&mut session, ptr::null_mut(), 9, ptr::null(), 0, 0) },
            0
        );
        session = Session::new(105).unwrap();
        assert_eq!(rd_clipboard_read(&session, 0, &mut data, &mut len), 0);
        assert!(!session.capture(105, 105, Some(&copy)));
        assert!(session.capture(106, 106, Some(&[])));
        assert_eq!(rd_clipboard_read(&session, 0, &mut data, &mut len), 1);
        assert_eq!(len, 0);
    }

    #[test]
    fn non_text_invalid_and_oversized_copies_never_become_payloads() {
        let mut session = Session::new(u32::MAX).unwrap();
        assert!(!session.capture(0, 0, None));
        assert!(!session.capture(1, 1, Some(&[0xd800])));
        assert!(!session.capture(2, 2, Some(&[1, 0, 2])));
        let text = vec![65; LIMIT + 1];
        assert!(!session.capture(3, 3, Some(&text)));
        assert!(session.latest.is_empty());
        assert!(!session.capture(3, 3, Some(&text[..LIMIT])));
        assert!(session.capture(4, 4, Some(&text[..LIMIT])));
        assert_eq!(session.latest.len(), LIMIT);
        assert_eq!(session.version, 1);
    }

    #[test]
    fn reconnect_invalidates_the_old_token_and_busy_writes_are_bounded() {
        let old = Session::new(42).unwrap();
        let mut session = Session::new(42).unwrap();
        assert_eq!(rd_clipboard_matches(&session, &old.id), 0);
        assert_eq!(rd_clipboard_matches(&session, &session.id), 1);
        assert!(session.id.iter().all(|&c| (c as u8).is_ascii_hexdigit()));
        // A null window fails acquisition before calling OpenClipboard.
        let text = [65u16];
        for (attempt, expected) in [(0, 100), (9, 100), (10, -2)] {
            assert_eq!(
                unsafe {
                    rd_clipboard_apply(&mut session, ptr::null_mut(), 1, text.as_ptr(), 1, attempt)
                },
                expected
            );
        }
        assert_eq!(session.applied, 0);
    }
}
