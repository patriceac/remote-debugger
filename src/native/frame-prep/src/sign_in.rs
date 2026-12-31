//! Read-only identity checks on the caller's thread. No desktop handle, image
//! pixels, input events or credentials cross this boundary.
use crate::{
    desktop_state::rd_capture_bound,
    wts::{rd_console_active, rd_console_locked},
};
use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicI64, Ordering},
    },
};
use windows_sys::Win32::{
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW},
        Threading::GetCurrentProcessId,
    },
    UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN},
};
use windows_sys::{Win32::System::Registry::*, core::PCWSTR, w};

fn read_text(path: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut bytes = size_of_val(&buffer) as u32;
    if unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            path,
            name,
            RRF_RT_REG_SZ | RRF_NOEXPAND,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    } != 0
        || !bytes.is_multiple_of(2)
    {
        return None;
    }
    let value = buffer.get(..bytes as usize / 2)?.strip_suffix(&[0])?;
    String::from_utf16(value).ok()
}

fn tile(expected: &str, selected: &str, provider: &str, pin: bool) -> bool {
    let required = if pin {
        "D6886603-9D2F-4EB2-B667-1971041FA96B"
    } else {
        "60B78E88-EAD8-445C-9CFD-0B87F74EA6CD"
    };
    let provider = provider
        .strip_prefix('{')
        .and_then(|v| v.strip_suffix('}'))
        .unwrap_or(provider);
    !expected.is_empty()
        && expected.eq_ignore_ascii_case(selected)
        && provider.eq_ignore_ascii_case(required)
}

/// # Safety
/// Only the expected user SID is borrowed. The caller never supplies a registry path.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_signin_tile(sid: PCWSTR, len: i32, pin: i32) -> i32 {
    if sid.is_null() || !(1..=184).contains(&len) || !matches!(pin, 0 | 1) {
        return 0;
    }
    let value = unsafe { std::slice::from_raw_parts(sid, len as usize) };
    let Ok(expected) = String::from_utf16(value) else {
        return 0;
    };
    if !expected.starts_with("S-1-")
        || !expected[4..]
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'-')
    {
        return 0;
    }
    let name: Vec<_> = value.iter().copied().chain([0]).collect();
    let Some(selected) = read_text(
        w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Authentication\\LogonUI"),
        w!("SelectedUserSID"),
    ) else {
        return 0;
    };
    let Some(provider) = read_text(
        w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Authentication\\LogonUI\\UserTile"),
        name.as_ptr(),
    ) else {
        return 0;
    };
    i32::from(tile(&expected, &selected, &provider, pin == 1))
}

const BOOT: &str = "(Get-CimInstance Win32_OperatingSystem -Property LastBootUpTime -ErrorAction Stop).LastBootUpTime.ToUniversalTime().Ticks";

fn boot_ticks(text: &str) -> Option<i64> {
    if !text.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    text.parse()
        .ok()
        .filter(|n| (1..=3_155_378_975_999_999_999).contains(n))
}

// Preserve the boot identifier already saved in restart grants. Only cache a
// successful observation, so an unavailable provider never arms a restart.
#[unsafe(no_mangle)]
extern "system" fn rd_boot_ticks() -> i64 {
    static TICKS: Mutex<Option<i64>> = Mutex::new(None);
    let Ok(mut entry) = TICKS.lock() else {
        return 0;
    };
    if entry.is_none() {
        *entry = crate::cim::query(BOOT).as_deref().and_then(boot_ticks);
    }
    entry.unwrap_or_default()
}

fn expected_image(clock: bool) -> Option<PathBuf> {
    let mut buffer = [0u16; 260];
    let length = unsafe {
        if clock {
            GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32)
        } else {
            GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32)
        }
    } as usize;
    if length == 0 || length >= buffer.len() {
        return None;
    }
    let dir = PathBuf::from(String::from_utf16(&buffer[..length]).ok()?);
    Some(dir.join(if clock {
        r"SystemApps\Microsoft.LockApp_cw5n1h2txyewy\LockApp.exe"
    } else {
        "LogonUI.exe"
    }))
}

fn matches_image(session: i32, owner: i32, image: &str, clock: bool) -> bool {
    session > 0
        && session == owner
        && expected_image(clock).is_some_and(|expected| {
            expected
                .as_os_str()
                .eq_ignore_ascii_case(std::ffi::OsStr::new(image))
        })
}

/// # Safety
/// The host lends the observed process image for exactly len UTF-16 units.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_signin_image(
    session: i32,
    owner: i32,
    path: *const u16,
    len: i32,
    clock: i32,
) -> i32 {
    if path.is_null() || !(1..=32767).contains(&len) || !matches!(clock, 0 | 1) {
        return 0;
    }
    let units = unsafe { std::slice::from_raw_parts(path, len as usize) };
    i32::from(
        String::from_utf16(units)
            .is_ok_and(|image| matches_image(session, owner, &image, clock == 1)),
    )
}

fn session_matches(worker: i32, target: i32, locked: i32, active: u32, state: i32) -> bool {
    worker > 0
        && target == worker
        && active == worker as u32
        && (locked == 0 || (locked == worker && state == 1))
}

#[unsafe(no_mangle)]
extern "system" fn rd_signin_current(target: i32, locked: i32) -> i32 {
    let mut worker = 0;
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut worker) } == 0
        || worker > i32::MAX as u32
    {
        return 0;
    }
    let state = if locked > 0 {
        rd_console_locked(locked)
    } else {
        -1
    };
    if !session_matches(worker as i32, target, locked, rd_console_active(), state) {
        return 0;
    }
    let name = (*b"Winlogon").map(u16::from);
    unsafe { rd_capture_bound(name.as_ptr(), name.len() as i32) }
}

static DISMISSED: AtomicI64 = AtomicI64::new(0);

fn clock_guard(slot: &AtomicI64, session: i64, frame: bool) -> bool {
    if session <= 0 {
        return false;
    }
    if frame {
        slot.compare_exchange(session, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    } else {
        slot.swap(session, Ordering::SeqCst) != session
    }
}

#[unsafe(no_mangle)]
extern "system" fn rd_signin_clock(session: i64, frame: i32) -> i32 {
    i32::from(matches!(frame, 0 | 1) && clock_guard(&DISMISSED, session, frame == 1))
}

#[unsafe(no_mangle)]
extern "system" fn rd_signin_locked(session: i32) -> i32 {
    i32::from(
        session > 0 && rd_console_locked(session) == 1 && rd_console_active() == session as u32,
    )
}

#[unsafe(no_mangle)]
extern "system" fn rd_session_ending() -> i32 {
    i32::from(unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrong_account_or_provider_blocks_the_return() {
        let sid = "S-1-5-21-1-2-3-1002";
        let provider = "{D6886603-9D2F-4EB2-B667-1971041FA96B}";
        assert!(tile(sid, sid, provider, true));
        assert!(!tile(sid, sid, provider, false));
        assert!(!tile(sid, "", provider, true));
        assert!(!tile(sid, sid, "", true));
    }
    #[test]
    fn only_known_boot_times_identify_a_restart() {
        assert_eq!(boot_ticks("638390496000000000"), Some(638390496000000000));
        for invalid in ["", "0", "+1", "3155378976000000000", "1\n2"] {
            assert_eq!(boot_ticks(invalid), None);
        }
    }
    #[test]
    fn never_accept_a_different_windows_prompt_or_session() {
        let logon = expected_image(false).unwrap();
        let image = logon.to_str().unwrap();
        assert!(matches_image(3, 3, image, false));
        assert!(!matches_image(3, 2, image, false));
        assert!(!matches_image(3, 3, image, true));
        assert!(!matches_image(
            3,
            3,
            logon.with_file_name("consent.exe").to_str().unwrap(),
            false
        ));
        assert!(session_matches(3, 3, 3, 3, 1));
        assert!(!session_matches(3, 3, 3, 3, -1));
        assert!(!session_matches(3, 3, 0, 2, 1));
        assert!(!session_matches(0, 0, 0, 0, 1));
    }
    #[test]
    fn stale_frames_do_not_reset_the_current_clock_guard() {
        let slot = AtomicI64::new(0);
        assert!(clock_guard(&slot, 42, false));
        assert!(!clock_guard(&slot, 41, true));
        assert!(!clock_guard(&slot, 42, false));
        assert!(clock_guard(&slot, 42, true));
        assert!(clock_guard(&slot, 42, false));
    }
}
