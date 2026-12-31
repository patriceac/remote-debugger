//! Run the existing invitation on its own UI thread. A queued button click
//! cannot outlive its ten-second window or a change of active Windows user.
use crate::{LIFETIME, Mode, Notice, Status, Style, paint::wide};
use std::time::Instant;
use windows_sys::Win32::{Foundation::WAIT_FAILED, UI::WindowsAndMessaging::*};

pub fn invite(mut style: Style, mut current: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    if !current() {
        return false;
    }
    style.mode = Mode::Invitation;
    let Ok(notice) = Notice::show(style) else {
        return false;
    };
    if !current() || notice.poll() != Status::Visible {
        return false;
    }
    while start.elapsed() < LIFETIME && current() {
        match notice.poll() {
            Status::Visible if pump(33) => (),
            Status::AllowClicked => {
                return notice.close() && start.elapsed() < LIFETIME && current();
            }
            _ => return false,
        }
    }
    false
}

pub fn pump(wait_ms: u32) -> bool {
    unsafe {
        if MsgWaitForMultipleObjectsEx(
            0,
            std::ptr::null(),
            wait_ms,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        ) == WAIT_FAILED
        {
            return false;
        }
        let mut msg = MSG::default();
        for _ in 0..32 {
            if PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) == 0 {
                break;
            }
            if msg.message == WM_QUIT {
                PostQuitMessage(msg.wParam as i32);
                return false;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    true
}

pub fn sharing_question(text: &str, title: &str) -> bool {
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide(title).as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES
    }
}

#[test]
fn cancelled_before_display_does_not_open_an_invitation() {
    let style = Style {
        language: crate::Language::English,
        dark: false,
        mode: Mode::Invitation,
    };
    assert!(!invite(style, || false));
}
