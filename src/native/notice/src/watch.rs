//! UI-thread notifications, delivered once. Never hold a borrow across an
//! event handler: the handler can close this window or open its replacement.
use crate::{Status, ffi::rd_notice_poll, share::rd_share_poll};
use std::{cell::RefCell, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{KillTimer, SetTimer},
};

type Report = extern "system" fn(u64, u32, u32);

#[derive(Clone, Copy)]
struct Watch {
    id: usize,
    token: u64,
    tray: bool,
    report: Report,
}
thread_local! {
    static WATCHES: RefCell<Vec<Watch>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn stop(token: u64, tray: bool) {
    WATCHES.with_borrow_mut(|list| {
        if let Some(i) = list.iter().position(|w| (w.token, w.tray) == (token, tray)) {
            let item = list.swap_remove(i);
            unsafe {
                KillTimer(null_mut(), item.id);
            }
        }
    })
}

// A callback must be rooted for the entire lifetime of the UI host.
#[unsafe(no_mangle)]
pub extern "system" fn rd_notice_watch(token: u64, kind: u32, report: Report) -> i32 {
    if token == 0 || kind > 1 {
        return 0;
    }
    let tray = kind == 1;
    WATCHES.with_borrow_mut(|list| {
        if list.iter().any(|w| (w.token, w.tray) == (token, tray)) {
            return 0;
        }
        let id = unsafe { SetTimer(null_mut(), 0, if tray { 100 } else { 33 }, Some(timer)) };
        if id == 0 {
            return 0;
        }
        list.push(Watch {
            id,
            token,
            tray,
            report,
        });
        1
    })
}

unsafe extern "system" fn timer(_: HWND, _: u32, id: usize, _: u32) {
    let Some(w) = WATCHES.with_borrow(|list| list.iter().find(|item| item.id == id).copied())
    else {
        return;
    };
    let status = if w.tray {
        if rd_share_poll(w.token) == 0 {
            return;
        }
        Status::EndSupport as u32
    } else {
        rd_notice_poll(w.token)
    };
    if status == Status::Visible as u32 {
        return;
    }
    stop(w.token, w.tray);
    (w.report)(w.token, u32::from(w.tray), status);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    thread_local! { static CALLS: Cell<u32> = const {Cell::new(0)}; }
    extern "system" fn report(token: u64, _: u32, _: u32) {
        stop(token, false);
        CALLS.set(CALLS.get() + 1);
    }
    #[test]
    fn closing_removes_queued_ticks_and_terminal_delivery_is_reentrant() {
        let start = || {
            assert_eq!(rd_notice_watch(99, 0, report), 1);
            assert_eq!(rd_notice_watch(99, 0, report), 0);
            WATCHES.with_borrow(|list| list[0].id)
        };
        let id = start();
        stop(99, false);
        unsafe {
            timer(null_mut(), 0, id, 0);
        }
        assert_eq!(CALLS.get(), 0);
        let id = start();
        // Missing window produces one terminal failure and no more events.
        unsafe {
            timer(null_mut(), 0, id, 0);
            timer(null_mut(), 0, id, 0);
        }
        assert_eq!(CALLS.get(), 1);
    }
}
