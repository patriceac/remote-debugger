//! The registry hint is used for display only. Every support action must still
//! pass the receiver's own checks. Ignore stale hints and other Windows logins.
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::*,
        Security::*,
        System::{Registry::*, RemoteDesktop::*, Services::*, Threading::*},
    },
    core::w,
};
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    pub ready: bool,
    pub relay: bool,
    pub sharing: bool,
    pub scope: Option<String>,
    pub support_enabled: bool,
    pub busy: bool,
    pub receiving: bool,
    pub incoming: Option<rd_local_api::incoming::Share>,
    pub receiving_minutes: Option<u64>,
}
fn standby_pid() -> Option<u32> {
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
fn console() -> Option<u32> {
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
pub fn is_admin_user() -> bool {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut size = 0;
        let mut elevation = 0i32;
        let ok = GetTokenInformation(
            token,
            TokenElevationType,
            (&raw mut elevation).cast(),
            4,
            &mut size,
        );
        CloseHandle(token);
        if ok == 0 {
            return false;
        }
        if elevation == TokenElevationTypeLimited || elevation == TokenElevationTypeFull {
            return true;
        }
        let mut sid = [0u32; 20];
        let mut len = size_of_val(&sid) as u32;
        let mut yes = 0;
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            sid.as_mut_ptr().cast(),
            &mut len,
        ) != 0
            && CheckTokenMembership(null_mut(), sid.as_ptr() as _, &mut yes) != 0
            && yes != 0
    }
}
impl Presence {
    pub fn read() -> Self {
        Self::verified().unwrap_or_default()
    }
    pub fn for_user(root: &std::path::Path) -> Self {
        let receiving = crate::tray::incoming_share();
        let notice = receiving
            .then(rd_local_api::incoming::Share::current_with_minutes)
            .flatten();
        Self {
            support_enabled: support_preference(root),
            busy: crate::installed::busy(),
            receiving,
            incoming: notice.map(|(share, _)| share),
            receiving_minutes: notice.and_then(|(_, minutes)| minutes),
            ..Self::read()
        }
    }
    fn verified() -> Option<Self> {
        let id = console()?;
        let mut data = [0u8; 512];
        let mut len = data.len() as u32;
        let ok = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\RemoteDebugger\\Standby"),
                w!("Presence"),
                RRF_RT_REG_BINARY,
                null_mut(),
                data.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if ok != ERROR_SUCCESS {
            return None;
        }
        let info: serde_json::Value = serde_json::from_slice(data.get(..len as usize)?).ok()?;
        let scope = info["scope"].as_str()?;
        if info["sessionId"] != id
            || info["ready"] != true
            || info["pid"] != standby_pid()?
            || scope.len() != 64
            || !scope
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'A'..=b'F'))
        {
            return None;
        }
        let mut value = [0u16; 66];
        let mut bytes = size_of_val(&value) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\RemoteDebugger"),
                w!("AllWindowsUsers"),
                RRF_RT_REG_SZ,
                null_mut(),
                value.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        let sharing = result == ERROR_SUCCESS
            && bytes == 130
            && value[..64].iter().copied().eq(scope.encode_utf16());
        Some(Self {
            ready: true,
            relay: info["relayConnected"] == true,
            sharing,
            scope: Some(scope.into()),
            ..Self::default()
        })
    }
}

// The controller's inbound opt-in is a separate, per-login preference.
// Absence, a legacy maintenance file or any parse error means no opt-in.
pub(super) fn support_preference(root: &std::path::Path) -> bool {
    #[derive(serde::Deserialize)]
    struct Saved {
        #[serde(rename = "Enabled")]
        enabled: bool,
    }
    let Ok(file) = rd_update_job::pin_file(&root.join("support-enabled.json")) else {
        return false;
    };
    if !file.metadata().is_ok_and(|m| m.len() <= 4096) {
        return false;
    }
    serde_json::from_reader::<_, Saved>(file).is_ok_and(|v| v.enabled)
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
    rd_local_api::machine_name().is_ok_and(|name| name.eq_ignore_ascii_case("PC-PATRICE"))
        && standby_pid().is_some()
        && active_user()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn support_opt_in_belongs_to_the_login_and_never_comes_from_readiness() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("support-enabled.json");
        std::fs::write(dir.join("admin-maintenance.json"), r#"{"Enabled":true}"#).unwrap();
        assert!(!support_preference(&dir));
        for (contents, saved) in [
            (r#"{"Enabled":true}"#, true),
            (r#"{"Enabled":false}"#, false),
            ("{}", false),
            ("invalid", false),
        ] {
            std::fs::write(&path, contents).unwrap();
            assert_eq!(support_preference(&dir), saved);
        }
        std::fs::remove_file(dir.join("admin-maintenance.json")).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
