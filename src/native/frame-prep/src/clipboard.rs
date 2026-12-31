//! Text-only clipboard for a single authorized interactive desktop. A new
//! session records the current Windows sequence without opening the clipboard.
use rand_core::{OsRng, RngCore};
use std::{io, ptr, slice};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        DataExchange::*,
        Memory::*,
    },
    UI::WindowsAndMessaging::*,
};
use zeroize::Zeroize;

const TEXT: u32 = 13; // CF_UNICODETEXT
const LIMIT: usize = 512 * 1024;
const WORK: u32 = WM_APP + 1;
const STOP: u32 = WM_APP + 2;

#[derive(Default)]
pub(crate) struct Session {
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
            applied: 0,
            version: 0,
            latest: Vec::new(),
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
        self.latest.zeroize();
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

impl Drop for Session {
    fn drop(&mut self) {
        self.id.zeroize();
        self.latest.zeroize();
    }
}

impl Session {
    pub(crate) fn begin() -> io::Result<Self> {
        let baseline = unsafe { GetClipboardSequenceNumber() };
        if baseline == 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Self::new(baseline).ok_or_else(|| io::ErrorKind::Other.into())
    }

    pub(crate) fn id(&self) -> String {
        String::from_utf16(&self.id).expect("ASCII clipboard ID")
    }

    pub(crate) fn latest_after(&self, after: i64) -> Option<(i64, String)> {
        if self.version <= after || self.version == 0 {
            return None;
        }
        Some((self.version, String::from_utf16(&self.latest).ok()?))
    }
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

pub(crate) fn changed(session: &mut Session, hwnd: HWND) {
    let sequence = unsafe { GetClipboardSequenceNumber() };
    if sequence == session.baseline {
        return;
    }
    let Some(_open) = Open::acquire(hwnd) else {
        return;
    };
    unsafe {
        if GetClipboardSequenceNumber() != sequence {
            return;
        }
        if GetClipboardOwner() == hwnd || IsClipboardFormatAvailable(TEXT) == 0 {
            session.baseline = sequence;
            return;
        }
        let handle = GetClipboardData(TEXT);
        if handle.is_null() {
            return;
        }
        let count = (GlobalSize(handle) / 2).min(LIMIT + 1);
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            return;
        }
        let units = slice::from_raw_parts(data, count);
        let text = units.iter().position(|&x| x == 0).map(|end| &units[..end]);
        session.capture(sequence, GetClipboardSequenceNumber(), text);
        GlobalUnlock(handle);
    }
}

// The text owner remains alive until the synchronous OS transaction ends.
pub(crate) fn apply(
    session: &mut Session,
    hwnd: HWND,
    version: i64,
    text: &[u16],
    attempt: u32,
) -> i32 {
    if version <= session.applied {
        return 0;
    }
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
pub(crate) struct Window(HWND);
pub(crate) enum Event {
    Work,
    Changed,
    Tick,
}

impl Window {
    pub(crate) fn open() -> io::Result<Self> {
        unsafe {
            if CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) < 0 {
                return Err(io::ErrorKind::Other.into());
            }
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
            if hwnd.is_null()
                || AddClipboardFormatListener(hwnd) == 0
                || SetTimer(hwnd, 1, 1000, None) == 0
            {
                let error = io::Error::last_os_error();
                drop(Self(hwnd));
                return Err(error);
            }
            Ok(Self(hwnd))
        }
    }

    pub(crate) fn handle(&self) -> HWND {
        self.0
    }

    pub(crate) fn post(handle: usize, stop: bool) -> bool {
        handle != 0
            && unsafe { PostMessageW(handle as HWND, if stop { STOP } else { WORK }, 0, 0) != 0 }
    }

    pub(crate) fn run(&self, mut dispatch: impl FnMut(Event) -> bool) {
        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                if msg.hwnd == self.0 {
                    let event = match msg.message {
                        WM_CLIPBOARDUPDATE => Some(Event::Changed),
                        WORK => Some(Event::Work),
                        WM_TIMER => Some(Event::Tick),
                        STOP => break,
                        _ => None,
                    };
                    if let Some(event) = event {
                        if !dispatch(event) {
                            break;
                        }
                        continue;
                    }
                }
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                KillTimer(self.0, 1);
                RemoveClipboardFormatListener(self.0);
                DestroyWindow(self.0);
            }
            CoUninitialize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_baselines_exclude_old_copies_echo_and_racing_updates() {
        let mut session = Session::new(100).unwrap();
        let copy: Vec<_> = "new copy ☃🙂".encode_utf16().collect();
        assert!(!session.capture(100, 100, Some(&copy)));
        assert!(session.latest_after(-1).is_none());
        assert!(!session.capture(101, 102, Some(&copy)));
        assert!(session.capture(102, 102, Some(&copy)));
        assert_eq!(
            session.latest_after(0),
            Some((1, String::from_utf16(&copy).unwrap()))
        );
        assert!(session.latest_after(1).is_none());
        session.suppress(9, 103);
        assert!(!session.capture(103, 103, Some(&copy)));
        // A replay must never try opening the Windows clipboard.
        assert_eq!(apply(&mut session, ptr::null_mut(), 9, &[], 0), 0);
        session = Session::new(105).unwrap();
        assert!(session.latest_after(0).is_none());
        assert!(!session.capture(105, 105, Some(&copy)));
        assert!(session.capture(106, 106, Some(&[])));
        assert_eq!(session.latest_after(0), Some((1, String::new())));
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
        assert_ne!(session.id(), old.id());
        assert_eq!(session.id().len(), 32);
        assert!(session.id.iter().all(|&c| (c as u8).is_ascii_hexdigit()));
        // A null window fails acquisition before calling OpenClipboard.
        let text = [65u16];
        for (attempt, expected) in [(0, 100), (9, 100), (10, -2)] {
            assert_eq!(
                apply(&mut session, ptr::null_mut(), 1, &text, attempt),
                expected
            );
        }
        assert_eq!(session.applied, 0);
    }
}
