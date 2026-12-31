//! Machine sharing is a local decision. Even a verified command line cannot
//! replace the visible prompt on the active, unlocked Windows user desktop.
use crate::{desktop_state, host_launch, wts};
use std::ptr::null_mut;
use windows_sys::{
    Win32::System::{Registry::*, RemoteDesktop::ProcessIdToSessionId},
    core::PCWSTR,
    w,
};

const KEY: PCWSTR = w!("SOFTWARE\\RemoteDebugger");
const NAME: PCWSTR = w!("AllWindowsUsers");

fn scope(text: &str) -> Option<[u16; 65]> {
    if !rd_update_job::digest_id(text) {
        return None;
    }
    let mut value = [0; 65];
    for (out, ch) in value.iter_mut().zip(text.encode_utf16()) {
        *out = ch
    }
    Some(value)
}

fn enabled(value: &[u16; 65]) -> bool {
    let mut saved = [0u16; 65];
    let mut count = size_of_val(&saved) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            KEY,
            NAME,
            RRF_RT_REG_SZ | RRF_NOEXPAND,
            null_mut(),
            saved.as_mut_ptr().cast(),
            &mut count,
        )
    };
    result == 0 && count == size_of_val(&saved) as u32 && &saved == value
}

pub(crate) fn scope_enabled(identity: &str) -> bool {
    scope(identity).as_ref().is_some_and(enabled)
}

fn save(value: &[u16; 65], enable: bool) -> bool {
    if !enable {
        return !enabled(value)
            || unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, KEY, NAME) == 0 };
    }
    unsafe {
        RegSetKeyValueW(
            HKEY_LOCAL_MACHINE,
            KEY,
            NAME,
            REG_SZ,
            value.as_ptr().cast(),
            size_of_val(value) as u32,
        ) == 0
    }
}

pub(crate) fn local() -> bool {
    let mut session = 0;
    unsafe {
        ProcessIdToSessionId(std::process::id(), &mut session) != 0
            && session > 0
            && session == wts::rd_console_active()
            && wts::rd_console_locked(session as i32) == 0
            && desktop_state::default_desktop()
    }
}

fn decide(
    mut allowed: impl FnMut() -> bool,
    prompt: impl FnOnce() -> i32,
    commit: impl FnOnce() -> bool,
) -> i32 {
    if !allowed() {
        return 3;
    }
    match prompt() {
        0 => 1,
        1 if !allowed() => 3,
        1 if commit() => 0,
        _ => 2,
    }
}

pub(crate) fn confirm(identity: &str, choice: &str, language: &str) -> i32 {
    use rd_desktop::preferences::Language;
    use windows_sys::Win32::UI::Shell::IsUserAnAdmin;
    let enable = match choice {
        "on" => true,
        "off" => false,
        _ => return 3,
    };
    if !rd_local_api::product().is_ok_and(|root| host_launch::application_path(&root)) {
        return 3;
    }
    let Some(value) = scope(identity) else {
        return 3;
    };
    decide(
        || local() && unsafe { IsUserAnAdmin() != 0 },
        || {
            let lang = Language::from_code(language);
            let Some(label) = lang.lookup("WindowsSharing") else {
                return -1;
            };
            let Some(text) = lang.lookup(if enable {
                "WindowsSharingConfirm"
            } else {
                "WindowsSharingDisable"
            }) else {
                return -1;
            };
            i32::from(rd_notice::sharing_question(
                text,
                &format!("Remote Debugger — {label}"),
            ))
        },
        || save(&value, enable),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_explicit_consent_and_the_same_active_desktop_afterwards() {
        assert_eq!(decide(|| false, || unreachable!(), || unreachable!()), 3);
        assert_eq!(decide(|| true, || 0, || unreachable!()), 1);
        assert_eq!(decide(|| true, || -1, || unreachable!()), 2);
        let mut allowed = [true, false].into_iter();
        assert_eq!(
            decide(|| allowed.next().unwrap(), || 1, || unreachable!()),
            3
        );
        assert_eq!(decide(|| true, || 1, || true), 0);
    }

    #[test]
    fn only_a_canonical_sharing_scope_is_read() {
        assert!(scope(&"F".repeat(64)).is_some());
        assert!(scope(&"f".repeat(64)).is_none());
        assert!(scope(&"A".repeat(63)).is_none());
        assert!(scope(&"Z".repeat(64)).is_none());
    }
}
