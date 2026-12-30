//! Same-login, stop-only notification between the receiving tray and Give
//! control. A fresh event is owned by each visible share. An old button or
//! request can never name a later share. No connection secrets are mapped.
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::{
    Foundation::*,
    System::{Memory::*, Threading::*},
};

const NAME: &str = r"Local\RemoteDebugger.NativeTray.Share.v1";
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
fn event(id: u64) -> Vec<u16> {
    wide(&format!(
        r"Local\RemoteDebugger.NativeTray.Stop.v1.{id:016X}"
    ))
}
struct Handle(HANDLE);
impl Handle {
    fn new(raw: HANDLE) -> Option<Self> {
        if raw.is_null() { None } else { Some(Self(raw)) }
    }
    fn value(&self, write: Option<u64>) -> Option<u64> {
        let flags = if write.is_some() {
            FILE_MAP_WRITE
        } else {
            FILE_MAP_READ
        };
        // SAFETY: offset zero is page-aligned. View access is limited to one
        // atomic, unconditionally unmapped while the mapping is still held.
        unsafe {
            let view = MapViewOfFile(self.0, flags, 0, 0, 8);
            let word = view.Value.cast::<AtomicU64>().as_ref()?;
            if let Some(id) = write {
                word.store(id, Ordering::Release);
            }
            let id = word.load(Ordering::Acquire);
            UnmapViewOfFile(view);
            (id != 0).then_some(id)
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub struct Notice {
    id: u64,
    signal: Handle,
    _mapping: Handle,
}
impl Notice {
    pub fn begin() -> Option<Self> {
        Self::create(NAME)
    }
    fn create(name: &str) -> Option<Self> {
        let id = getrandom::u64().ok().filter(|n| *n != 0)?;
        // Both objects have the interactive user's normal DACL and are
        // local to their Windows session. Never inherit a pre-set signal.
        unsafe {
            let signal = Handle::new(CreateEventW(std::ptr::null(), 0, 0, event(id).as_ptr()))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                return None;
            }
            let mapping = Handle::new(CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                8,
                wide(name).as_ptr(),
            ))?;
            if GetLastError() == ERROR_ALREADY_EXISTS || mapping.value(Some(id))? != id {
                return None;
            }
            Some(Self {
                id,
                signal,
                _mapping: mapping,
            })
        }
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn requested(&self) -> bool {
        unsafe { WaitForSingleObject(self.signal.0, 0) == WAIT_OBJECT_0 }
    }
}

// A default handle can be rendered offline. Zero is never issued or accepted.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Share(u64);
impl Share {
    pub fn current() -> Option<Self> {
        Self::read(NAME)
    }
    fn read(name: &str) -> Option<Self> {
        let map = Handle::new(unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide(name).as_ptr()) })?;
        map.value(None).map(Self)
    }
    pub fn session_id(self, target: &str) -> String {
        format!(
            "{:X}",
            Sha256::digest(format!("{target}:receiver:{}", self.0))
        )
    }
    pub fn request_end(self) -> bool {
        self.request(NAME)
    }
    fn request(self, name: &str) -> bool {
        if Self::read(name) != Some(self) {
            return false;
        }
        let Some(signal) =
            Handle::new(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, event(self.0).as_ptr()) })
        else {
            return false;
        };
        unsafe { SetEvent(signal.0) != 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_current_visible_notice_receives_a_stop() {
        let name = format!(r"Local\RD.test.{}", crate::identifier().unwrap());
        assert_eq!(Share::read(&name), None);
        let first = Notice::create(&name).unwrap();
        let button = Share::read(&name).unwrap();
        assert!(Notice::create(&name).is_none());
        assert_ne!(button.session_id("a"), button.session_id("b"));
        assert!(!first.requested());
        assert!(button.request(&name));
        assert!(first.requested());
        assert!(!first.requested());
        drop(first);
        let next = Notice::create(&name).unwrap();
        assert!(!button.request(&name));
        assert!(!next.requested());
        assert_ne!(
            button.session_id("a"),
            Share::read(&name).unwrap().session_id("a")
        );
    }
}
