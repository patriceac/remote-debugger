//! While the desktop owns the workspace mutex the idle tray yields its icon.
//! Keep the active workspace restorable, including after Explorer restarts.
use crate::{App, draw::wide};
use std::ptr::null;
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::*},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};
pub const NOTIFY: u32 = WM_APP + 12;
#[derive(Default)]
pub struct Tray {
    shown: bool,
    pub reset: u32,
}
// The session notice owns End support while a separate receiver is active.
// Only observe its mutex. Holding it open would extend that icon's lifetime.
pub fn incoming_share() -> bool {
    unsafe {
        let handle = OpenMutexW(
            SYNCHRONIZATION_SYNCHRONIZE,
            0,
            w!(r"Local\RemoteDebugger.NativeTray.ActiveShare"),
        );
        if handle.is_null() {
            return false;
        }
        CloseHandle(handle);
        true
    }
}
impl App {
    pub fn tray_update(&mut self, visible: bool) {
        if self.isolated {
            return;
        }
        let visible = visible && !incoming_share();
        if self.tray.shown == visible {
            return;
        }
        unsafe {
            let mut data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as _,
                hWnd: self.hwnd,
                uID: 1,
                hIcon: LoadIconW(GetModuleHandleW(null()), 1usize as _),
                uCallbackMessage: NOTIFY,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
                ..Default::default()
            };
            if !visible {
                Shell_NotifyIconW(NIM_DELETE, &data);
                self.tray.shown = false;
                return;
            }
            self.tray.reset = RegisterWindowMessageW(w!("TaskbarCreated"));
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let tip = wide("Remote Debugger");
            data.szTip[..tip.len()].copy_from_slice(&tip);
            self.tray.shown = Shell_NotifyIconW(NIM_ADD, &data) != 0;
            if self.tray.shown {
                Shell_NotifyIconW(NIM_SETVERSION, &data);
            }
        }
    }
    pub fn tray_reset(&mut self) {
        self.tray.shown = false;
        self.tray_update(true);
    }
    pub fn tray_event(&mut self, wp: WPARAM, lp: LPARAM) {
        let command = match lp as u32 & 0xffff {
            WM_LBUTTONDBLCLK => 1,
            n if n == NIN_SELECT | 1 => 1,
            WM_CONTEXTMENU => self.tray_menu(wp),
            _ => return,
        };
        match command {
            1 => self.show_window(),
            2 if self.view.showing_controller_session() && self.playback.is_some() => {
                self.end_session()
            }
            3 => {
                // Equivalent to Quit in the ordinary Windows tray. Do not stop
                // the installed receiver, support service, or updater.
                unsafe {
                    let event = OpenEventW(
                        EVENT_MODIFY_STATE,
                        0,
                        w!(r"Local\RemoteDebugger.NativeTray.Quit"),
                    );
                    if !event.is_null() {
                        SetEvent(event);
                        CloseHandle(event);
                    }
                }
                self.closing = true;
                if self.playback.is_some() || self.view.status.connecting {
                    self.end_session()
                } else {
                    self.finish_close()
                }
            }
            _ => {}
        }
    }
    fn tray_menu(&self, wp: WPARAM) -> i32 {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return 0;
            }
            let end = if !self.view.showing_controller_session()
                || self.playback.is_none()
                || self.view.status.ending
            {
                MF_GRAYED
            } else {
                MF_ENABLED
            };
            AppendMenuW(menu, MF_STRING, 1, wide(self.view.text("Open")).as_ptr());
            AppendMenuW(
                menu,
                MF_STRING | end,
                2,
                wide(self.view.text("EndSupport")).as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, 3, wide(self.view.text("Quit")).as_ptr());
            SetForegroundWindow(self.hwnd);
            let mut p = POINT {
                x: wp as i16 as i32,
                y: (wp >> 16) as i16 as i32,
            };
            if wp as u32 == u32::MAX {
                GetCursorPos(&mut p);
            }
            let choice = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD,
                p.x,
                p.y,
                0,
                self.hwnd,
                null(),
            );
            DestroyMenu(menu);
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            choice
        }
    }
}
