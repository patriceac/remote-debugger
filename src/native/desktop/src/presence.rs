//! The registry hint is used for display only. Every support action must still
//! pass the receiver's own checks. Ignore stale hints and other Windows logins.
pub use rd_local_api::trial::{active_user, ready_for_trial, setup_pending};
use rd_local_api::trial::{console, standby_pid};
use std::ptr::null_mut;
use windows_sys::{
    Win32::{
        Foundation::*,
        Security::*,
        System::{Registry::*, Threading::*},
    },
    core::w,
};
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    pub ready: bool,
    pub pairing_code: Option<String>,
    pub warning: Option<String>,
    pub relay: bool,
    pub sharing: bool,
    pub scope: Option<String>,
    pub support_enabled: bool,
    pub busy: bool,
    pub receiving: bool,
    pub incoming: Option<rd_local_api::incoming::Share>,
    pub receiving_minutes: Option<u64>,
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
pub fn support_preference(root: &std::path::Path) -> bool {
    receiver_enabled(root, true)
}

/// A receiver-only login has no controller switch. Honor a saved opt-out
/// even if the previous controller key is missing or can no longer be read.
pub fn receiver_enabled(root: &std::path::Path, controller: bool) -> bool {
    #[derive(serde::Deserialize)]
    struct Saved {
        #[serde(rename = "Enabled")]
        enabled: bool,
    }
    if !controller && root.join("update-admin.dpapi").try_exists().unwrap_or(true) {
        return false;
    }
    let file = match rd_update_job::pin_file(&root.join("support-enabled.json")) {
        Ok(file) => file,
        Err(error) => {
            return !controller && error.kind() == std::io::ErrorKind::NotFound;
        }
    };
    if !file.metadata().is_ok_and(|m| m.len() <= 4096) {
        return false;
    }
    serde_json::from_reader::<_, Saved>(file).is_ok_and(|v| v.enabled)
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
        assert!(receiver_enabled(&dir, false));
        std::fs::write(dir.join("update-admin.dpapi"), b"invalid").unwrap();
        assert!(!receiver_enabled(&dir, false));
        std::fs::write(&path, r#"{"Enabled":true}"#).unwrap();
        assert!(!receiver_enabled(&dir, false));
        std::fs::remove_file(dir.join("update-admin.dpapi")).unwrap();
        for (contents, saved) in [
            (r#"{"Enabled":true}"#, true),
            (r#"{"Enabled":false}"#, false),
            ("{}", false),
            ("invalid", false),
        ] {
            std::fs::write(&path, contents).unwrap();
            assert_eq!(support_preference(&dir), saved);
            assert_eq!(receiver_enabled(&dir, false), saved);
        }
        std::fs::remove_file(dir.join("admin-maintenance.json")).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
