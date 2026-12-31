//! Windows can cancel a shutdown query. Only a confirmed OS shutdown is
//! terminal for viewers. Logoff and Restart Manager follow normal teardown.
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static ENDING: AtomicBool = AtomicBool::new(false);
static NOTIFY: OnceLock<fn()> = OnceLock::new();

pub fn windows_ending() -> bool {
    ENDING.load(Ordering::Acquire)
}

pub fn on_windows_ending(notify: fn()) {
    let _ = NOTIFY.set(notify);
}

fn confirmed(message: u32, result: usize, flags: isize, ending: impl FnOnce() -> bool) -> bool {
    message == WM_ENDSESSION
        && result != 0
        && flags as u32 & (ENDSESSION_LOGOFF | ENDSESSION_CLOSEAPP) == 0
        && ending()
}

pub(super) fn observe(message: u32, result: usize, flags: isize) {
    if confirmed(message, result, flags, || unsafe {
        GetSystemMetrics(SM_SHUTTINGDOWN) != 0
    }) && !ENDING.swap(true, Ordering::AcqRel)
        && let Some(notify) = NOTIFY.get()
    {
        notify();
    }
}

#[test]
fn only_confirmed_os_shutdown_is_terminal() {
    assert!(confirmed(WM_ENDSESSION, 1, 0, || true));
    assert!(!confirmed(WM_ENDSESSION, 1, 0, || false));
    for (message, result, flags) in [
        (WM_QUERYENDSESSION, 1, 0),
        (WM_ENDSESSION, 0, 0),
        (WM_ENDSESSION, 1, ENDSESSION_LOGOFF),
        (WM_ENDSESSION, 1, ENDSESSION_CLOSEAPP),
        (WM_CLOSE, 1, 0),
    ] {
        assert!(!confirmed(
            message,
            result,
            flags as isize,
            || unreachable!()
        ));
    }
}
