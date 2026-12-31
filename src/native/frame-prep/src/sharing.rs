//! Machine sharing is a local decision. Even a verified command line cannot
//! replace the visible prompt on the active, unlocked Windows user desktop.
#[path = "../../receiver/src/sharing.rs"]
mod binding;

use crate::{desktop_state, host_launch, identity::bytes, private_access, wts};
use std::ptr::null_mut;
use windows_sys::{
    Win32::System::{Registry::*, RemoteDesktop::ProcessIdToSessionId},
    core::PCWSTR,
    w,
};

const KEY: PCWSTR = w!("SOFTWARE\\RemoteDebugger");
const NAME: PCWSTR = w!("AllWindowsUsers");

/// # Safety
/// The caller lends a JSON tuple of public profile fields and a 64-byte output.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_sharing_scope(
    input: *const u8,
    len: usize,
    out: &mut [u8; 64],
) -> i32 {
    if len > 65_536 {
        return 0;
    }
    let Some([relay, security, group, device]) =
        unsafe { bytes(input, len) }.and_then(|b| serde_json::from_slice::<[String; 4]>(b).ok())
    else {
        return 0;
    };
    if !rd_update_job::digest_id(&device)
        || security.len() != 32
        || group.len() != 64
        || !security
            .bytes()
            .chain(group.bytes())
            .all(|b| b.is_ascii_hexdigit())
    {
        return 0;
    }
    out.copy_from_slice(binding::scope(&relay, &security, &group, &device).as_bytes());
    1
}

unsafe fn scope(text: *const u16, len: i32) -> Option<[u16; 65]> {
    if unsafe { private_access::rd_private_identity(text, len, 1) } != 1 {
        return None;
    }
    let mut value = [0; 65];
    value[..64].copy_from_slice(unsafe { std::slice::from_raw_parts(text, 64) });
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

/// # Safety
/// The host lends len UTF-16 code units for the duration of this call.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_sharing_enabled(text: *const u16, len: i32) -> i32 {
    i32::from(unsafe { scope(text, len) }.as_ref().is_some_and(enabled))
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

fn local() -> bool {
    let mut session = 0;
    let mut input = [0; 256];
    let mut thread = [0; 256];
    unsafe {
        ProcessIdToSessionId(std::process::id(), &mut session) != 0
            && session > 0
            && session == wts::rd_console_active()
            && wts::rd_console_locked(session as i32) == 0
            && desktop_state::rd_capture_desktop(&mut input, &mut thread) == 1
            && input[..8].iter().copied().eq("Default\0".encode_utf16())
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

/// # Safety
/// Both callbacks are borrowed synchronously on the caller's UI thread.
/// Only the existing local administrator prompt can return explicit approval.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_sharing_confirm(
    text: *const u16,
    len: i32,
    choice: i32,
    administrator: extern "system" fn() -> i32,
    prompt: extern "system" fn(i32) -> i32,
) -> i32 {
    let Some(value) = (unsafe { scope(text, len) }) else {
        return 3;
    };
    if !matches!(choice, 0 | 1)
        || !rd_local_api::product().is_ok_and(|root| host_launch::application_path(&root))
    {
        return 3;
    }
    decide(
        || administrator() == 1 && local(),
        || prompt(choice),
        || save(&value, choice == 1),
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
    fn only_a_protected_network_and_exact_device_can_form_a_scope() {
        let mut out = [0; 64];
        for (fingerprint, expected) in [('F', 1), ('f', 0)] {
            let input = serde_json::to_vec(&[
                "https://example.test".to_owned(),
                "A".repeat(32),
                "B".repeat(64),
                fingerprint.to_string().repeat(64),
            ])
            .unwrap();
            assert_eq!(
                unsafe { rd_sharing_scope(input.as_ptr(), input.len(), &mut out) },
                expected
            );
        }
        assert_eq!(
            &out,
            b"E5864929C7FDBDDDF33316CC62F337912D6B00A253AE7050AE0C805ED49BF8E4"
        );
    }
}
