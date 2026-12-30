//! One lease per established support session. The last handle releases the
//! updater and the Windows sleep request, even on an abnormal process exit.
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{Power::*, Threading::*},
    },
    core::w,
};

pub const EVENT: *const u16 = w!(r"Global\RemoteDebugger.ActiveSupport");
pub struct Activity {
    _update: Option<OwnedHandle>,
    power: Option<OwnedHandle>,
}
fn active(name: *const u16) -> Option<OwnedHandle> {
    unsafe {
        // A shared event is never reset by an individual session. An event a
        // different user owns may only allow us to retain a read handle.
        let mut h = CreateEventW(null(), 1, 1, name);
        if h.is_null() && GetLastError() == ERROR_ACCESS_DENIED {
            h = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, name)
        }
        (!h.is_null()).then(|| OwnedHandle::from_raw_handle(h))
    }
}
impl Activity {
    pub fn prevents_sleep(&self) -> bool {
        self.power.is_some()
    }
    pub fn hold() -> Self {
        let update = active(EVENT);
        let reason = REASON_CONTEXT {
            Version: 0,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: w!("Remote Debugger support session is active.").cast_mut(),
            },
        };
        let power = unsafe {
            let h = PowerCreateRequest(&reason);
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                None
            } else {
                let handle = OwnedHandle::from_raw_handle(h);
                (PowerSetRequest(h, PowerRequestSystemRequired) != 0).then_some(handle)
            }
        };
        Self {
            _update: update,
            power,
        }
    }
}
impl Drop for Activity {
    fn drop(&mut self) {
        if let Some(h) = &self.power {
            unsafe {
                PowerClearRequest(h.as_raw_handle(), PowerRequestSystemRequired);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_last_handle_releases_update_signal() {
        let name = crate::draw::wide(&format!(
            "Local\\RemoteDebugger.Test.{}",
            uuid::Uuid::new_v4()
        ));
        let one = active(name.as_ptr()).unwrap();
        let other = active(name.as_ptr()).unwrap();
        drop(one);
        unsafe { assert_eq!(WaitForSingleObject(other.as_raw_handle(), 0), WAIT_OBJECT_0) }
        drop(other);
        unsafe { assert!(OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()).is_null()) }
    }
}
