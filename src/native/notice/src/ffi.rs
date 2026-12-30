//! Small, value-only ABI. A stale token or a call on another thread fails.
//! Keep the module loaded until all notices have been closed on their UI thread.
use crate::{Language, Mode, Notice, Status, Style};
use std::{
    cell::RefCell,
    panic::catch_unwind,
    sync::atomic::{AtomicU64, Ordering},
};

thread_local! {
    static LIVE:RefCell<Vec<(u64,Notice)>>=const{RefCell::new(Vec::new())};
}
static NEXT: AtomicU64 = AtomicU64::new(1);

fn style(language: u32, dark: u32, mode: Mode) -> Option<Style> {
    Some(Style {
        language: match language {
            0 => Language::English,
            1 => Language::French,
            2 => Language::Spanish,
            _ => return None,
        },
        dark: match dark {
            0 => false,
            1 => true,
            _ => return None,
        },
        mode,
    })
}

/// English/French/Spanish = 0/1/2, light/dark = 0/1, connected/details = 0/1.
/// A zero token means the existing signed notice must be used instead.
#[unsafe(no_mangle)]
pub extern "system" fn rd_notice_show(language: u32, dark: u32, mode: u32) -> u64 {
    let mode = match mode {
        0 => Mode::Connected,
        1 => Mode::Details,
        _ => return 0,
    };
    open(language, dark, mode)
}

/// Display the local access question. The caller cannot select a response.
#[unsafe(no_mangle)]
pub extern "system" fn rd_invitation_show(language: u32, dark: u32) -> u64 {
    open(language, dark, Mode::Invitation)
}

fn open(language: u32, dark: u32, mode: Mode) -> u64 {
    catch_unwind(|| {
        let style = style(language, dark, mode)?;
        let token = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()?;
        let notice = Notice::show(style).ok()?;
        LIVE.try_with(|v| {
            v.try_borrow_mut().ok()?.push((token, notice));
            Some(token)
        })
        .ok()?
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// 0 failed, 1 visible, 2 dismissed, 3 expired, 4 End support, 5 View session.
/// A button action is delivered once. Close after processing any terminal result.
#[unsafe(no_mangle)]
pub extern "system" fn rd_notice_poll(token: u64) -> u32 {
    poll(token, false)
}

/// 0 failed, 1 visible, 2 dismissed, 3 timed out, 6 Allow, 7 Decline.
/// Only a signed host can act on the response for this invitation.
#[unsafe(no_mangle)]
pub extern "system" fn rd_invitation_poll(token: u64) -> u32 {
    poll(token, true)
}

// This is the dedicated invitation thread. Keep pumping its messages while
// the signed host rechecks cancellation and the active desktop. A queued
// click cannot outlive the original ten-second window.
#[unsafe(no_mangle)]
pub extern "system" fn rd_invitation_run(
    language: u32,
    dark: u32,
    current: extern "system" fn() -> i32,
) -> u32 {
    use windows_sys::Win32::{Foundation::WAIT_FAILED, UI::WindowsAndMessaging::*};
    let start = std::time::Instant::now();
    if current() != 1 {
        return 0;
    }
    let token = rd_invitation_show(language, dark);
    if token == 0 {
        return 0;
    }
    if current() != 1 || rd_invitation_poll(token) != Status::Visible as u32 {
        rd_notice_close(token);
        return 0;
    }
    let mut result = 0;
    while start.elapsed() < crate::LIFETIME && current() == 1 {
        let action = rd_invitation_poll(token);
        if action != Status::Visible as u32 {
            if start.elapsed() < crate::LIFETIME && current() == 1 {
                result = action;
            }
            break;
        }
        unsafe {
            if MsgWaitForMultipleObjectsEx(
                0,
                std::ptr::null(),
                33,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            ) == WAIT_FAILED
            {
                break;
            }
            let mut msg = MSG::default();
            for _ in 0..32 {
                if PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) == 0 {
                    break;
                }
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam as i32);
                    rd_notice_close(token);
                    return 0;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    if rd_notice_close(token) != 1 {
        return 0;
    }
    result
}

/// # Safety
/// The paired interactive caller provides two terminated UTF-16 strings.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_sharing_question(text: *const u16, title: *const u16) -> i32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    if text.is_null() || title.is_null() {
        return 0;
    }
    i32::from(
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text,
                title,
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
            )
        } == IDYES,
    )
}

fn poll(token: u64, invitation: bool) -> u32 {
    catch_unwind(|| {
        LIVE.try_with(|v| {
            let live = v.try_borrow().ok()?;
            let notice = &live.iter().find(|p| p.0 == token)?.1;
            (notice.invitation() == invitation).then(|| notice.poll())
        })
        .ok()
        .flatten()
    })
    .ok()
    .flatten()
    .unwrap_or(Status::Failed) as u32
}

/// For an explicit local tray action on an existing persistent detail window.
/// 1 = active, 0 = invalid, wrong mode, unavailable or Windows denied activation.
#[unsafe(no_mangle)]
pub extern "system" fn rd_notice_activate(token: u64) -> u32 {
    catch_unwind(|| {
        LIVE.try_with(|v| {
            let live = v.try_borrow().ok()?;
            Some(live.iter().find(|p| p.0 == token)?.1.activate() as u32)
        })
        .ok()
        .flatten()
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// Dispose this exact notice. 1 = disposed, 0 = failure or invalid token.
#[unsafe(no_mangle)]
pub extern "system" fn rd_notice_close(token: u64) -> u32 {
    catch_unwind(|| {
        crate::watch::stop(token, false);
        LIVE.try_with(|v| {
            let mut live = v.try_borrow_mut().ok()?;
            let i = live.iter().position(|p| p.0 == token)?;
            if !live[i].1.close() {
                return None;
            }
            live.swap_remove(i);
            Some(1)
        })
        .ok()
        .flatten()
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

#[test]
fn malformed_arguments_and_stale_handles_fail_before_show() {
    extern "system" fn cancelled() -> i32 {
        0
    }
    assert_eq!(rd_invitation_run(0, 0, cancelled), 0);
    assert_eq!(rd_notice_show(3, 0, 0), 0);
    assert_eq!(rd_notice_show(0, 2, 0), 0);
    assert_eq!(rd_notice_show(0, 0, 2), 0);
    assert_eq!(rd_invitation_show(3, 0), 0);
    assert_eq!(rd_invitation_show(1, 2), 0);
    assert_eq!(rd_invitation_poll(0), 0);
    assert_eq!(rd_notice_poll(0), 0);
    assert_eq!(rd_notice_activate(u64::MAX), 0);
    assert_eq!(rd_notice_close(u64::MAX), 0);
}
