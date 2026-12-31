//! Fixed operations in the service only. The existing broker owns the
//! verified image lease and approved caller throughout these calls.
use crate::{
    user_context::standard_token_sid,
    wts::{self, launch::*},
};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, ERROR_NO_TOKEN, GetLastError, HANDLE},
    Security::{SetTokenInformation, TOKEN_DUPLICATE, TOKEN_QUERY, TokenSessionId},
    System::Threading::{GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken},
};

pub(super) fn software_worker(session: i32, sid: &str, order: &str) -> io::Result<OwnedHandle> {
    if !hex_id(order) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let no_user = || io::Error::from_raw_os_error(ERROR_NO_TOKEN as i32);
    let user = wts::user_token(session, sid).map_err(|_| no_user())?;
    if standard_token_sid(&user).as_deref() != Some(sid) {
        return Err(denied());
    }
    let primary = duplicate(&user)?;
    let dir = product()?;
    if !wts::unlocked(session, sid) {
        return Err(no_user());
    }
    Ok(start(&primary, &["--user-software", order], &dir)?.1)
}

/// # Safety
/// The host lends the SID and a synchronous .NET RunImpersonated callback.
/// The callback duplicates the borrowed handle before using it. Rust owns
/// the original until the host restores the caller's execution context.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_console_scope(
    session: i32,
    sid: *const u8,
    len: usize,
    apply: Option<extern "system" fn(HANDLE) -> i32>,
) -> i32 {
    let Some(apply) = apply else {
        return 0;
    };
    if sid.is_null() || !(1..=256).contains(&len) {
        return 0;
    }
    let Ok(sid) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(sid, len) }) else {
        return 0;
    };
    let Ok(user) = wts::user_token(session, sid) else {
        return 0;
    };
    if !wts::unlocked(session, sid) {
        return 0;
    }
    apply(user.as_raw_handle())
}

fn service_token(session: i32) -> io::Result<OwnedHandle> {
    let service = product()?.join(r"Support\RemoteDebugger.Support.exe");
    if !std::env::current_exe()?
        .as_os_str()
        .eq_ignore_ascii_case(service.as_os_str())
        || session <= 0
        || wts::rd_console_active() != session as u32
    {
        return Err(denied());
    }
    // An impersonating broker thread must never fall back to process rights.
    let mut raw = null_mut();
    unsafe {
        if OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut raw) != 0 {
            drop(OwnedHandle::from_raw_handle(raw));
            return Err(denied());
        }
        if GetLastError() != ERROR_NO_TOKEN {
            return Err(denied());
        }
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut raw) == 0 {
            return Err(io::Error::last_os_error());
        }
        let source = OwnedHandle::from_raw_handle(raw);
        let sid = wts::token_sid(&source, 0).ok_or_else(denied)?;
        if !sid.iter().copied().eq("S-1-5-18".encode_utf16().chain([0])) {
            return Err(denied());
        }
        let primary = duplicate(&source)?;
        if SetTokenInformation(
            primary.as_raw_handle(),
            TokenSessionId,
            (&raw const session).cast(),
            4,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(primary)
    }
}

fn unattended(args: &[&str]) -> bool {
    matches!(
        args,
        ["--unattended-agent"] | ["--unattended-agent", "--service-desktop"]
    ) || matches!(
        update_args(args),
        Some(
            ["--unattended-agent", "--agent"]
                | ["--unattended-agent", "--service-desktop", "--agent"]
        )
    )
}

/// # Safety
/// The signed SCM host supplies its fixed worker mode and a writable pid.
/// A caller cannot select an executable, profile, or working directory.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_service_desktop(data: *const u8, len: usize, pid: &mut i32) -> u32 {
    if data.is_null() || !(1..=16384).contains(&len) {
        return ERROR_INVALID_PARAMETER;
    }
    launch(
        unsafe { std::slice::from_raw_parts(data, len) },
        pid,
        |req, args| {
            if !req.sid.is_empty()
                || !req.working_directory.as_os_str().is_empty()
                || !unattended(args)
            {
                return Err(denied());
            }
            let dir = product()?;
            let token = service_token(req.session)?;
            if wts::rd_console_active() != req.session as u32 {
                return Err(denied());
            }
            start(&token, args, &dir)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_launch_only_accepts_its_fixed_worker_modes() {
        assert!(unattended(&["--unattended-agent"]));
        assert!(unattended(&["--unattended-agent", "--service-desktop"]));
        assert!(!unattended(&[
            "--agent",
            "--resume-update",
            &"t".repeat(64)
        ]));
        assert!(!unattended(&[
            "--unattended-agent",
            "--user-software",
            &"a".repeat(32)
        ]));
        assert!(!unattended(&[
            "--unattended-agent",
            "--agent",
            "--resume-update",
            "bad"
        ]));
    }
}
