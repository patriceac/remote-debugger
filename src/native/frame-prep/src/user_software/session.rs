//! Fail closed if the worker cannot establish its process identity or console state.
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LocalFree},
        Security::{Authorization::ConvertSidToStringSidW, *},
        System::{RemoteDesktop::*, Threading::*},
    },
    core::w,
};

pub(super) fn standard_sid() -> Option<String> {
    #[repr(C)]
    struct User {
        token: TOKEN_USER,
        storage: [u8; SECURITY_MAX_SID_SIZE as usize],
    }

    unsafe {
        let mut raw = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut raw) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(raw);
        let mut elevated = 1u32;
        let mut user: User = std::mem::zeroed();
        let mut size = 0;
        if GetTokenInformation(
            raw,
            TokenElevation,
            (&raw mut elevated).cast(),
            4,
            &mut size,
        ) == 0
            || elevated != 0
            || GetTokenInformation(
                raw,
                TokenUser,
                (&raw mut user).cast(),
                size_of::<User>() as u32,
                &mut size,
            ) == 0
        {
            return None;
        }
        let sid = user.token.User.Sid;
        if sid.is_null()
            || IsWellKnownSid(sid, WinLocalSystemSid) != 0
            || IsWellKnownSid(sid, WinAnonymousSid) != 0
        {
            return None;
        }

        // Check the same process token even if the calling thread is impersonating.
        let mut copy = null_mut();
        if DuplicateToken(token.as_raw_handle(), SecurityIdentification, &mut copy) == 0 {
            return None;
        }
        let copy = OwnedHandle::from_raw_handle(copy);
        for kind in [WinBuiltinGuestsSid, WinBuiltinAdministratorsSid] {
            let mut group = [0u32; 20];
            let mut member = 0;
            size = size_of_val(&group) as u32;
            if CreateWellKnownSid(kind, null_mut(), group.as_mut_ptr().cast(), &mut size) == 0
                || CheckTokenMembership(
                    copy.as_raw_handle(),
                    group.as_mut_ptr().cast(),
                    &mut member,
                ) == 0
                || member != 0
            {
                return None;
            }
        }
        let mut text = null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return None;
        }
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1;
        }
        let result = String::from_utf16(std::slice::from_raw_parts(text, n)).ok();
        LocalFree(text.cast());
        result
    }
}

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
