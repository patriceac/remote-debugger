//! Console session identity. A failed query must never be treated
//! as evidence of either an unlocked desktop or a signed-out console.
#[path = "wts_launch.rs"]
pub(crate) mod launch;
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_DATA, ERROR_NO_TOKEN, ERROR_RETRY, GetLastError,
        LocalFree,
    },
    Security::{Authorization::ConvertSidToStringSidW, *},
    System::RemoteDesktop::*,
};

pub(super) fn token_sid(token: &OwnedHandle, session: u32) -> Option<Vec<u16>> {
    #[repr(C)]
    struct User {
        token: TOKEN_USER,
        storage: [u8; SECURITY_MAX_SID_SIZE as usize],
    }

    unsafe {
        let mut actual = u32::MAX;
        let mut size = 0;
        let mut user: User = std::mem::zeroed();
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenSessionId,
            (&raw mut actual).cast(),
            4,
            &mut size,
        ) == 0
            || actual != session
            || GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                (&raw mut user).cast(),
                size_of::<User>() as u32,
                &mut size,
            ) == 0
        {
            return None;
        }
        let mut text = null_mut();
        if ConvertSidToStringSidW(user.token.User.Sid, &mut text) == 0 {
            return None;
        }
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1;
        }
        let sid = std::slice::from_raw_parts(text, n + 1).to_vec();
        LocalFree(text.cast());

        Some(sid)
    }
}

pub(super) fn user_token(session: i32, expected: &str) -> io::Result<OwnedHandle> {
    if session <= 0 || expected.is_empty() || expected.eq_ignore_ascii_case("S-1-5-18") {
        return Err(launch::denied());
    }
    let mut raw = null_mut();
    let token = unsafe {
        if WTSQueryUserToken(session as u32, &mut raw) == 0 {
            return Err(io::Error::last_os_error());
        }
        if raw.is_null() {
            return Err(launch::denied());
        }
        OwnedHandle::from_raw_handle(raw)
    };
    let sid = token_sid(&token, session as u32).ok_or_else(launch::denied)?;
    if !sid.iter().copied().eq(expected.encode_utf16().chain([0])) {
        return Err(launch::denied());
    }
    Ok(token)
}

#[path = "wts_view.rs"]
mod view;
pub use view::{rd_console_active, rd_console_locked};

pub(super) fn unlocked(session: i32, sid: &str) -> bool {
    session > 0
        && rd_console_active() == session as u32
        && user_token(session, sid).is_ok()
        && rd_console_locked(session) == 0
        && rd_console_active() == session as u32
}

// The service receives only a SID. The token handle never leaves this call.
pub(super) fn rd_console_identity(session: &mut i32, sid: &mut [u16; 256]) -> u32 {
    *session = 0;
    sid[0] = 0;
    unsafe {
        let id = WTSGetActiveConsoleSessionId();
        if matches!(id, 0 | u32::MAX) {
            return 0;
        }
        if id > i32::MAX as u32 {
            return ERROR_INVALID_DATA;
        }
        let mut raw = null_mut();
        if WTSQueryUserToken(id, &mut raw) == 0 {
            match GetLastError() {
                ERROR_NO_TOKEN => {}
                err => return err.max(1),
            }
        } else {
            if raw.is_null() {
                return ERROR_ACCESS_DENIED;
            }
            let token = OwnedHandle::from_raw_handle(raw);
            let Some(name) = token_sid(&token, id) else {
                return ERROR_ACCESS_DENIED;
            };
            if name.len() < 2 || name.len() > sid.len() {
                return ERROR_INVALID_DATA;
            }
            sid[..name.len()].copy_from_slice(&name);
        }
        if WTSGetActiveConsoleSessionId() != id {
            return ERROR_RETRY;
        }
        *session = id as i32;
        0
    }
}
