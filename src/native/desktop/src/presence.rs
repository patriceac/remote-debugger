//! The registry hint is used for display only. Every support action must still
//! pass the receiver's own checks. Ignore stale hints and other Windows logins.
pub use rd_local_api::trial::{active_user, ready_for_trial, setup_pending};
use rd_local_api::trial::{console, standby_pid};
use std::ptr::null_mut;
use windows_sys::{
    Win32::{Foundation::ERROR_SUCCESS, System::Registry::*},
    core::w,
};
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    pub ready: bool,
    pub pairing_code: Option<String>,
    pub warning: Option<String>,
    pub relay: bool,
    pub support_enabled: bool,
    pub busy: bool,
    pub receiving: bool,
    pub reconnecting: bool,
    pub mobile_controller: Option<bool>,
    pub started_utc: Option<String>,
    pub disconnect_deadline_utc: Option<String>,
    pub incoming: Option<rd_local_api::incoming::Share>,
    pub receiving_minutes: Option<u64>,
    pub reconnect_seconds: Option<u64>,
}
impl Presence {
    pub(super) fn receiver_state(&self, receiving: bool) -> &'static str {
        match (receiving, self.reconnecting, self.ready) {
            (true, true, _) => "reconnecting",
            (true, false, _) => "connected",
            (false, _, true) => "ready",
            (false, _, false) => "disabled",
        }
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
            ..Self::verified().unwrap_or_default()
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
        Self::from_hint(data.get(..len as usize)?, id, standby_pid()?)
    }

    fn from_hint(data: &[u8], session: u32, pid: u32) -> Option<Self> {
        let info: serde_json::Value = serde_json::from_slice(data).ok()?;
        if info["sessionId"] != session || info["pid"] != pid || info["ready"] != true {
            return None;
        }
        Some(Self {
            ready: true,
            relay: info["relayConnected"].as_bool()?,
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
    fn standby_readiness_is_bound_to_the_service_and_this_login() {
        let hint = br#"{"pid":13,"sessionId":4,"ready":true,"relayConnected":true}"#;
        let presence = Presence::from_hint(hint, 4, 13).unwrap();
        assert!(presence.ready && presence.relay && !presence.support_enabled);
        assert!(Presence::from_hint(hint, 5, 13).is_none());
        assert!(Presence::from_hint(hint, 4, 14).is_none());
        let stopped = br#"{"pid":13,"sessionId":4,"ready":false,"relayConnected":false}"#;
        assert!(Presence::from_hint(stopped, 4, 13).is_none());
    }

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
