//! Single GUI thread. Window messages never wait for discovery or video I/O.
#[path = "text_fields.rs"]
pub(super) mod text_fields;
#[path = "viewer_shortcuts.rs"]
mod viewer_shortcuts;
use crate::{App, draw::*, model::*, preferences::*};
use std::{
    cell::RefCell,
    io,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
pub(super) use viewer_shortcuts::ViewerShortcuts;
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::{
                NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
                WTSUnRegisterSessionNotification,
            },
        },
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::w,
};
thread_local! {static STATE: RefCell<Option<App>> = const {RefCell::new(None)};}
pub fn titlebar(hwnd: HWND, dark: bool) {
    let enable = dark as i32;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as _,
            (&raw const enable).cast(),
            4,
        );
    }
}
pub fn run(mut app: App, mut host_tick: impl FnMut(&mut App, bool)) -> io::Result<()> {
    let _accessibility = crate::accessibility::start();
    let _drawing =
        Drawing::start().ok_or_else(|| io::Error::other("Could not start Windows drawing"))?;
    unsafe {
        let module = GetModuleHandleW(null());
        let class = w!("RemoteDebugger.Native.Workspace");
        let icon = LoadIconW(module, 1usize as _);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as _,
            style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(procedure),
            hInstance: module,
            lpszClassName: class,
            hIcon: icon,
            hIconSm: icon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(io::Error::last_os_error());
        }
        let p = app.placement;
        let title = wide(&format!("Remote Debugger {VERSION}"));
        let hwnd = CreateWindowExW(
            0,
            class,
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            p.x,
            p.y,
            p.width,
            p.height,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        app.hwnd = hwnd;
        app.dpi = GetDpiForWindow(hwnd).max(96);
        titlebar(hwnd, app.dark);
        if SetTimer(hwnd, 1, 100, None) == 0 {
            let error = io::Error::last_os_error();
            DestroyWindow(hwnd);
            return Err(error);
        }
        // The video timer also checks the active desktop if WTS is unavailable.
        WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        app.tray_update(true);
        let visible = app.local.hidden_since.is_none();
        STATE.with(|slot| *slot.borrow_mut() = Some(app));
        if visible {
            ShowWindow(
                hwnd,
                if p.maximized {
                    SW_SHOWMAXIMIZED
                } else {
                    SW_SHOWNORMAL
                },
            );
            UpdateWindow(hwnd);
        }
        let mut msg = MSG::default();
        let mut next_host = Instant::now();
        let result = loop {
            match GetMessageW(&mut msg, null_mut(), 0, 0) {
                0 => break Ok(()),
                -1 => break Err(io::Error::last_os_error()),
                _ => {
                    if msg.hwnd == hwnd
                        && msg.message == WM_TIMER
                        && msg.wParam == 1
                        && Instant::now() >= next_host
                    {
                        // Poll outside the window procedure. The host borrows its
                        // entry-thread lifecycle for exactly one message loop.
                        STATE.with(|slot| {
                            if let Some(app) = slot.borrow_mut().as_mut()
                                && !app.closing
                            {
                                host_tick(app, false);
                            }
                        });
                        next_host = Instant::now() + Duration::from_millis(500);
                    }
                    if matches!(
                        msg.message,
                        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP
                    ) && STATE.with(|slot| {
                        slot.borrow_mut()
                            .as_mut()
                            .is_some_and(|app| app.viewer_text(&msg))
                    }) {
                        continue;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    let power =
                        STATE.with(|slot| slot.borrow_mut().as_mut().and_then(App::take_power));
                    if let Some(power) = power {
                        let outcome = power.run(|| {
                            STATE.with(|slot| {
                                let mut state = slot.borrow_mut();
                                let Some(app) = state.as_mut() else {
                                    return false;
                                };
                                if Instant::now() >= next_host && !app.closing {
                                    host_tick(app, false);
                                    next_host = Instant::now() + Duration::from_millis(500);
                                }
                                !app.closing && app.playback.is_some() && !app.view.status.ending
                            })
                        });
                        STATE.with(|slot| {
                            if let Some(app) = slot.borrow_mut().as_mut() {
                                app.finish_power(outcome);
                            }
                        });
                    }
                    let pending = STATE
                        .with(|slot| slot.borrow_mut().as_mut().and_then(App::take_maintenance));
                    if let Some(show) = pending {
                        let error = show().err().map(|_| "MaintUnavailable");
                        STATE.with(|slot| {
                            if let Some(app) = slot.borrow_mut().as_mut() {
                                app.finish_panel(error);
                            }
                        });
                    }
                }
            }
        };
        if let Some(mut app) = STATE.with(|slot| slot.borrow_mut().take()) {
            if result.is_ok() {
                host_tick(&mut app, true);
            }
            app.tray_update(false);
        }
        if IsWindow(hwnd) != 0 {
            DestroyWindow(hwnd);
        }
        result
    }
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    #[cfg(feature = "native-host")]
    if msg == WM_ENDSESSION {
        crate::shutdown::observe(msg, wp, lp);
    }
    unsafe {
        match msg {
            WM_GETOBJECT => {
                if let Some(result) = crate::accessibility::object(hwnd, wp, lp) {
                    return result;
                }
            }
            WM_SETFOCUS | WM_KILLFOCUS => crate::accessibility::focus(hwnd, msg == WM_SETFOCUS),
            WM_NCDESTROY => crate::accessibility::destroy(hwnd),
            WM_DESTROY => {
                WTSUnRegisterSessionNotification(hwnd);
                PostQuitMessage(0);
                return 0;
            }
            WM_ERASEBKGND => return 1,
            WM_GETMINMAXINFO => {
                let limits = &mut *(lp as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                limits.ptMinTrackSize = POINT {
                    x: 1060 * dpi / 96,
                    y: 720 * dpi / 96,
                };
                return 0;
            }
            WM_DPICHANGED => {
                let r = &*(lp as *const RECT);
                STATE.with(|slot| {
                    if let Ok(mut state) = slot.try_borrow_mut()
                        && let Some(app) = state.as_mut()
                    {
                        app.dpi = wp as u16 as u32;
                    }
                });
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                return 0;
            }
            _ => {}
        }
        let result = STATE.with(|slot| {
            let mut state = slot.try_borrow_mut().ok()?;
            let app = state.as_mut()?;
            let result = app.message(msg, wp, lp);
            if app.dirty {
                app.dirty = false;
                InvalidateRect(hwnd, null(), 0);
            }
            result
        });
        if let Some(value) = result {
            return value;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}
impl App {
    fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(self.hwnd, &mut ps);
            let mut bounds = RECT::default();
            GetClientRect(self.hwnd, &mut bounds);
            let (w, h) = (bounds.right, bounds.bottom);
            if w > 0 && h > 0 && !dc.is_null() {
                let mem = CreateCompatibleDC(dc);
                let bitmap = CreateCompatibleBitmap(dc, w, h);
                let buffered = !mem.is_null() && !bitmap.is_null();
                let backup = if buffered {
                    SelectObject(mem, bitmap)
                } else {
                    null_mut()
                };
                let canvas = Canvas::new(
                    if buffered { mem } else { dc },
                    self.dpi,
                    Palette::new(self.dark),
                );
                let dpi = self.dpi as i32;
                let units = |n: i32| (n * 96 + dpi - 1) / dpi;
                self.view.draw(&canvas, units(w), units(h));
                self.paint_video(&canvas);
                self.view.viewer_overlays(&canvas);
                if self.view.modal {
                    self.view.settings(&canvas, units(w), units(h));
                }
                self.sync_device_hints();
                crate::accessibility::update(self.hwnd, self.dpi, &self.view);
                drop(canvas);
                if buffered {
                    BitBlt(dc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                    SelectObject(mem, backup);
                }
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                if !mem.is_null() {
                    DeleteDC(mem);
                }
            }
            EndPaint(self.hwnd, &ps);
        }
    }
    fn save_bounds(&mut self) {
        if self.isolated || self.view_only || self.view.full {
            return;
        }
        unsafe {
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as _,
                ..Default::default()
            };
            if GetWindowPlacement(self.hwnd, &mut placement) != 0 {
                let b = placement.rcNormalPosition;
                let location = Placement {
                    x: b.left,
                    y: b.top,
                    width: b.right - b.left,
                    height: b.bottom - b.top,
                    maximized: self.maximized,
                };
                if location.width > 0 && location.height > 0 && location != self.placement {
                    let _ = location.save(&self.view.root);
                }
            }
        }
    }
    fn select_local_text(&mut self, msg: u32, x: i32, y: i32) -> bool {
        let word = msg == WM_LBUTTONDBLCLK;
        let down = word || msg == WM_LBUTTONDOWN;
        let action = if down {
            self.view.hit(x, y)
        } else {
            self.view.pressed
        };
        let extend = || !down || unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        let selected = match action {
            Some(Action::Diagnostic(field)) => self.tools_select(field, x, y, extend(), word),
            Some(Action::ChatPanel(crate::chat::PanelAction::Prompt))
                if self.view.page == Page::Screen =>
            {
                self.view.chat.select_prompt(x, extend(), word)
            }
            _ => false,
        };
        if !selected {
            return false;
        }
        self.view.focus = action;
        self.dirty = true;
        if msg == WM_LBUTTONDOWN {
            self.view.pressed = action;
            unsafe {
                SetCapture(self.hwnd);
            }
        } else if msg == WM_LBUTTONUP || word {
            self.view.pressed = None;
            unsafe {
                if GetCapture() == self.hwnd {
                    ReleaseCapture();
                }
            }
        }
        true
    }

    fn message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.installed_busy
            && matches!(msg, WM_CLOSE | crate::tray::NOTIFY)
            && unsafe { IsWindowEnabled(self.hwnd) } == 0
        {
            return Some(0);
        }
        let mut pos = POINT {
            x: lp as i16 as i32,
            y: (lp >> 16) as i16 as i32,
        };
        if msg == WM_MOUSEWHEEL {
            unsafe {
                ScreenToClient(self.hwnd, &mut pos);
            }
        }
        let x = pos.x * 96 / self.dpi as i32;
        let y = pos.y * 96 / self.dpi as i32;
        if self.text_scrollbar(msg, x, y) {
            return Some(0);
        }
        if self.process_header_message(msg, wp, lp, x, y) {
            return Some(if msg == WM_SETCURSOR { 1 } else { 0 });
        }
        if msg == WM_DROPFILES {
            self.file_drop(wp);
            return Some(0);
        }
        if self.view.modal && self.settings_message(msg, wp, lp, x, y) {
            return Some(0);
        }
        if !self.view.modal {
            if matches!(msg, WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION) && self.position_ime() {
                return None;
            }
            if msg == WM_CONTEXTMENU && self.edit_menu(lp)
                || msg == WM_KEYUP && wp == VK_APPS as usize && self.edit_menu(-1)
                || matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN)
                    && wp == VK_F10 as usize
                    && unsafe { GetKeyState(VK_SHIFT as i32) } < 0
                    && self.edit_menu(-1)
            {
                return Some(0);
            }
            if matches!(
                msg,
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_MOUSEMOVE
            ) && matches!(self.view.page, Page::Screen | Page::Diagnostics)
                && self.select_local_text(msg, x, y)
            {
                return Some(0);
            }
            if msg == WM_CHAR && self.view.phone_modal() {
                self.phone_char(wp as u16);
                return Some(0);
            }
            if msg == WM_CHAR && self.chat_char(wp as u16) {
                return Some(0);
            }
            if self.view.page == Page::Connection && msg == WM_CHAR && self.device_char(wp as u16) {
                return Some(0);
            }
            if self.view.page == Page::Files
                && match msg {
                    WM_LBUTTONDOWN => self.file_mouse_down(x, y),
                    WM_MOUSEMOVE => self.file_mouse_move(x, y),
                    WM_LBUTTONUP => self.file_mouse_up(),
                    WM_LBUTTONDBLCLK => self.file_double_click(x, y),
                    WM_CHAR => self.file_char(wp as u16),
                    _ => false,
                }
            {
                return Some(0);
            }
            if matches!(self.view.page, Page::Diagnostics | Page::Processes)
                && msg == WM_CHAR
                && self.tools_char(wp as u16)
            {
                return Some(0);
            }
        }
        if self.scroll_mouse(msg, x, y) {
            return Some(0);
        }
        if self.monitor_message(msg, wp, lp, x, y) {
            return Some(0);
        }
        if self.viewer_input(msg, wp, lp, pos) {
            return Some(0);
        }
        match msg {
            WM_CLIPBOARDUPDATE => self.clipboard_changed(),
            crate::tray::NOTIFY => self.tray_event(wp, lp),
            id if id >= 0xc000 && id == self.tray.reset => self.tray_reset(),
            WM_PAINT => self.paint(),
            WM_TIMER if wp == 2 => self.full_timer(),
            WM_TIMER => self.tick(),
            WM_WTSSESSION_CHANGE
                if matches!(wp as u32, WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT) =>
            {
                self.local_desktop_locked()
            }
            WM_ENDSESSION if wp != 0 => {
                self.tray_update(false);
                return None;
            }
            crate::playback::WAKE => self.update_picture(),
            WM_SIZE => {
                if self.minimized != (wp as u32 == SIZE_MINIMIZED) {
                    self.invalidate_discovery();
                    self.minimized = wp as u32 == SIZE_MINIMIZED;
                    if self.minimized {
                        self.pause_video()
                    } else {
                        self.start_video()
                    }
                }
                if wp as u32 != SIZE_MINIMIZED {
                    self.maximized = wp as u32 == SIZE_MAXIMIZED;
                    self.dirty = true;
                }
            }
            WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_SETTINGCHANGE => {
                self.dark = self.view.prefs.theme.dark();
                titlebar(self.hwnd, self.dark);
                self.dirty = true;
            }
            WM_SYSKEYDOWN if wp as u16 == VK_F12 && self.view.page == Page::Screen => {
                if lp & (1 << 30) == 0 {
                    self.key(wp as u16)
                }
            }
            WM_KEYDOWN => {
                if !matches!(wp as u16, VK_RETURN | VK_F12) || lp & (1 << 30) == 0 {
                    self.key(wp as u16)
                }
            }
            WM_MOUSEWHEEL => self.scroll(((wp >> 16) as i16 as i32) / 120, x, y),
            WM_MOUSEMOVE => {
                let hover = self.view.hit(x, y);
                if hover != self.view.pointer {
                    self.view.pointer = hover;
                    self.dirty = true;
                    let mut tracking = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        ..Default::default()
                    };
                    unsafe {
                        TrackMouseEvent(&mut tracking);
                    }
                }
            }
            0x02a3 => {
                self.view.pointer = None;
                self.dirty = true;
            }
            WM_SETCURSOR if lp as u16 == HTCLIENT as u16 && self.view.pointer.is_some() => {
                unsafe {
                    SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                }
                return Some(1);
            }
            WM_LBUTTONDOWN => {
                self.view.pressed = self.view.hit(x, y);
                if self.view.pressed.is_none() {
                    self.view.dropdown = None
                }
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.dirty = true
            }
            WM_LBUTTONUP => {
                let pressed = self.view.pressed.take();
                unsafe {
                    ReleaseCapture();
                }
                if let Some(a) = self.view.hit(x, y)
                    && pressed == Some(a)
                {
                    self.action(a)
                }
                self.dirty = true
            }
            WM_LBUTTONDBLCLK => {
                if let Some(Action::Row(i)) = self.view.hit(x, y)
                    && self.view.roster.selected == i
                {
                    self.action(Action::Connect)
                }
            }
            WM_KILLFOCUS | WM_CANCELMODE => {
                self.cancel_chat_control();
                self.release_keys();
                self.view.pressed = None;
                self.dirty = true
            }
            WM_CAPTURECHANGED => {
                self.view.pressed = None;
                self.dirty = true
            }
            WM_CLOSE => {
                self.save_bounds();
                if !self.isolated && !self.closing {
                    self.hide_window();
                    return Some(0);
                }
                self.tray_update(false);
                return None;
            }
            _ => return None,
        }
        Some(0)
    }
}
