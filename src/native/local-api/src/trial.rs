//! The installed host and native workspace share the same local launch checks.
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::*,
        Security::*,
        System::{RemoteDesktop::*, Services::*, Threading::*},
    },
    core::w,
};
pub fn standby_pid() -> Option<u32> {
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return None;
        }
        let svc = OpenServiceW(scm, w!("RemoteDebuggerStandby"), SERVICE_QUERY_STATUS);
        CloseServiceHandle(scm);
        if svc.is_null() {
            return None;
        }
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut bytes = 0;
        let ok = QueryServiceStatusEx(
            svc,
            SC_STATUS_PROCESS_INFO,
            (&raw mut status).cast(),
            size_of_val(&status) as _,
            &mut bytes,
        );
        CloseServiceHandle(svc);
        (ok != 0 && status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0)
            .then_some(status.dwProcessId)
    }
}
pub fn console() -> Option<u32> {
    unsafe {
        let mut id = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut id) == 0
            || id == 0
            || id != WTSGetActiveConsoleSessionId()
        {
            return None;
        }
        let mut info = null_mut();
        let mut len = 0u32;
        if WTSQuerySessionInformationW(null_mut(), id, WTSSessionInfoEx, &mut info, &mut len) == 0 {
            return None;
        }
        let unlocked = len as usize >= size_of::<WTSINFOEXW>() && !info.is_null() && {
            let item = &*info.cast::<WTSINFOEXW>();
            item.Level == 1
                && item.Data.WTSInfoExLevel1.SessionId == id
                && item.Data.WTSInfoExLevel1.SessionFlags == 1
        };
        WTSFreeMemory(info.cast());
        unlocked.then_some(id)
    }
}

/// A pending profile or upgrade belongs to the original signed setup.
/// Never switch Windows desktops, request elevation, or resolve ambiguity
/// by silently skipping a pending setup.
pub fn setup_pending(root: &std::path::Path, product: &std::path::Path) -> bool {
    [
        root.join("admin.pending.rdadmin"),
        root.join("internet.pending.rdrelay"),
        product.join(r"Support\pending-update.json"),
        product.join(r"Updater\applying.json"),
    ]
    .iter()
    .any(|p| p.try_exists().unwrap_or(true))
}

pub fn active_user() -> bool {
    use windows_sys::Win32::System::StationsAndDesktops::*;
    if console().is_none() {
        return false;
    }
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut size = 0;
        let mut elevation = TOKEN_ELEVATION::default();
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of_val(&elevation) as u32,
            &mut size,
        );
        CloseHandle(token);
        if ok == 0 || elevation.TokenIsElevated != 0 {
            return false;
        }
        // Read a desktop name only. The thread must already belong to the
        // normal unlocked console desktop with the same input desktop.
        let input = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if input.is_null() {
            return false;
        }
        let default = [input, GetThreadDesktop(GetCurrentThreadId())]
            .into_iter()
            .all(|desktop| {
                let mut name = [0u16; 64];
                let mut used = 0;
                !desktop.is_null()
                    && GetUserObjectInformationW(
                        desktop,
                        UOI_NAME,
                        name.as_mut_ptr().cast(),
                        size_of_val(&name) as u32,
                        &mut used,
                    ) != 0
                    && name
                        .iter()
                        .copied()
                        .take_while(|c| *c != 0)
                        .eq("Default".encode_utf16())
            });
        CloseDesktop(input);
        default
    }
}
pub fn ready_for_trial() -> bool {
    crate::machine_name().is_ok_and(|name| name.eq_ignore_ascii_case("PC-PATRICE"))
        && standby_pid().is_some()
        && active_user()
}
