//! Account and known-folder checks shared by WinGet and the software worker.
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr::{self, null_mut},
    slice,
};
use windows_sys::{
    Win32::{
        Foundation::LocalFree,
        Security::{Authorization::ConvertSidToStringSidW, *},
        System::{
            Com::CoTaskMemFree,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
        UI::Shell::SHGetKnownFolderPath,
    },
    core::GUID,
};

pub(crate) fn folder(id: &GUID) -> io::Result<PathBuf> {
    let mut raw = ptr::null_mut();
    unsafe {
        let status = SHGetKnownFolderPath(id, 0, ptr::null_mut(), &mut raw);
        if raw.is_null() || status < 0 {
            CoTaskMemFree(raw.cast());
            return Err(io::Error::from_raw_os_error(status));
        }
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let path = PathBuf::from(OsString::from_wide(slice::from_raw_parts(raw, len)));
        CoTaskMemFree(raw.cast());
        if !path.is_absolute() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(path)
    }
}

pub(crate) fn standard_sid() -> Option<String> {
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
