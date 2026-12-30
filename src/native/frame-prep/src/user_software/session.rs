//! Fail closed if the worker cannot establish its console state.
use std::{
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::{RemoteDesktop::*, Threading::*},
    },
    core::w,
};

pub(super) fn current() -> bool {
    unsafe {
        let mut id = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut id) == 0
            || matches!(id, 0 | u32::MAX)
            || id != WTSGetActiveConsoleSessionId()
        {
            return false;
        }
        let (mut buffer, mut bytes) = (null_mut(), 0);
        if WTSQuerySessionInformationW(null_mut(), id, WTSSessionInfoEx, &mut buffer, &mut bytes)
            == 0
            || buffer.is_null()
        {
            return false;
        }
        let unlocked = bytes as usize >= size_of::<WTSINFOEXW>() && {
            let info = &*buffer.cast::<WTSINFOEXW>();
            info.Level == 1
                && info.Data.WTSInfoExLevel1.SessionId == id
                && info.Data.WTSInfoExLevel1.SessionState == WTSActive
                && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
        };
        WTSFreeMemory(buffer.cast());
        unlocked && WTSGetActiveConsoleSessionId() == id
    }
}

/// The object lifetime serializes workers in this session. No thread owns the mutex.
pub(super) fn acquire() -> io::Result<Option<OwnedHandle>> {
    unsafe {
        let handle = CreateMutexW(null(), 0, w!("Local\\RemoteDebugger.UserSoftware"));
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let created = GetLastError() != ERROR_ALREADY_EXISTS;
        Ok(created.then_some(OwnedHandle::from_raw_handle(handle)))
    }
}
