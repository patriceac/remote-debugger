use super::{Action, CLOSE, FINISH, HIDE, Language, Options, Progress, SHOW, STAGE, now, paint};
use crate::dialog::{Template, dark_caption, round_window, work_area};
use crate::draw::{Canvas, Drawing, Palette, Rect, wide};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ptr::{null, null_mut},
    rc::Rc,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{
                DRAWITEMSTRUCT, ICC_PROGRESS_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx,
                PBM_SETMARQUEE, PBM_SETPOS, PBM_SETSTEP, PBM_STEPIT, PBS_MARQUEE, PBS_SMOOTH,
                PROGRESS_CLASS, WM_MOUSELEAVE,
            },
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Input::KeyboardAndMouse::{
                EnableWindow, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
                VK_RETURN,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const BAR: i32 = 100;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct Panel {
    options: Options,
    language: Language,
    progress: Cell<Progress>,
    message: RefCell<String>,
    shutdown: Cell<Option<paint::Shutdown>>,
    step_bar: Cell<bool>,
    hot: Cell<HWND>,
    cancelled: Arc<AtomicBool>,
    _drawing: Drawing,
}

// Only the opening thread may dispatch to a window. Take an Rc before any
// Win32 call or callback, which may synchronously destroy the same window.
thread_local! {
    static PANELS: RefCell<HashMap<HWND, Rc<Panel>>> = RefCell::default();
}
fn lookup(hwnd: HWND) -> Option<Rc<Panel>> {
    PANELS.with_borrow(|panels| panels.get(&hwnd).cloned())
}

impl Panel {
    fn initialize(&self, hwnd: HWND, owner: HWND) -> bool {
        let lang = self.language;
        let restart = self.options.restart;
        unsafe {
            let create = |class, id: i32, name: &str, style: u32| {
                CreateWindowExW(
                    0,
                    class,
                    wide(name).as_ptr(),
                    WS_CHILD | WS_VISIBLE | style,
                    0,
                    0,
                    1,
                    1,
                    hwnd,
                    id as _,
                    GetModuleHandleW(null()),
                    null(),
                )
            };
            let button = |id, name, style| {
                let b = create(w!("BUTTON"), id, name, BS_OWNERDRAW as u32 | style);
                !b.is_null() && SetWindowSubclass(b, Some(button_proc), 1, 0) != 0
            };
            SetWindowTextW(
                hwnd,
                wide(lang.text(if restart {
                    "RestartRemotePc"
                } else {
                    "ShutdownRemotePc"
                }))
                .as_ptr(),
            );
            if !button(IDCANCEL, lang.text("Cancel"), WS_TABSTOP) {
                return false;
            }
            if restart {
                if !button(IDCLOSE, lang.text("Close"), 0) {
                    return false;
                }
            } else {
                InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                    dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                    dwICC: ICC_PROGRESS_CLASS,
                });
                let bar = create(PROGRESS_CLASS, BAR, "", PBS_MARQUEE | PBS_SMOOTH);
                if bar.is_null() {
                    return false;
                }
                dark_caption(hwnd, self.options.dark);
                // This host can load classic common controls without marquee support.
                // Advance the same indicator from the clock timer in that case.
                if SendMessageW(bar, PBM_SETMARQUEE, 1, 100) == 0 {
                    self.step_bar.set(true);
                    SendMessageW(bar, PBM_SETSTEP, 3, 0);
                    SendMessageW(bar, PBM_STEPIT, 0, 0);
                }
            }
            let Some(area) = work_area(owner) else {
                return false;
            };
            let mut center = area;
            if !owner.is_null() && IsIconic(owner) == 0 {
                GetWindowRect(owner, &mut center);
            }
            let dpi = GetDpiForWindow(if owner.is_null() { hwnd } else { owner }).max(96);
            let mut bounds = if restart {
                Rect(0, 0, 596, 420).scaled(dpi)
            } else {
                Rect(0, 0, 590, 375).scaled((dpi * 96 / 120).max(96))
            };
            if !restart {
                AdjustWindowRectExForDpi(
                    &mut bounds,
                    GetWindowLongW(hwnd, GWL_STYLE) as u32,
                    0,
                    GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
                    dpi,
                );
            }
            let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
            let x = ((center.left + center.right - width) / 2)
                .clamp(area.left, (area.right - width).max(area.left));
            let y = ((center.top + center.bottom - height) / 2)
                .clamp(area.top, (area.bottom - height).max(area.top));
            if SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            ) == 0
            {
                return false;
            }
            self.layout(hwnd);
        }
        true
    }

    fn layout(&self, hwnd: HWND) {
        unsafe {
            let dpi = GetDpiForWindow(hwnd).max(96);
            let units = if self.options.restart { dpi } else { 96 };
            let place = |id, area: Rect| {
                let r = area.scaled(units);
                MoveWindow(
                    GetDlgItem(hwnd, id),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    1,
                );
            };
            let cancel = GetDlgItem(hwnd, IDCANCEL);
            let caption = self.progress.get().button(self.language);
            SetWindowTextW(cancel, wide(caption).as_ptr());
            let dc = GetDC(hwnd);
            if dc.is_null() {
                return;
            }
            let c = Canvas::from_hdc(dc, units, Palette::new(self.options.dark));
            if self.options.restart {
                let width = (c.measure(caption, 14, false, 0).0 + 26).clamp(88, 568);
                place(IDCANCEL, Rect(582 - width, 375, width, 31));
                place(IDCLOSE, Rect(565, 1, 29, 27));
                let b = Rect(0, 0, 596, 420).scaled(dpi);
                round_window(hwnd, b.right, b.bottom, (18 * dpi / 96) as i32);
            } else {
                let mut area = RECT::default();
                GetClientRect(hwnd, &mut area);
                let layout = paint::Shutdown::measure(
                    &c,
                    dpi,
                    Rect(0, 0, area.right, area.bottom),
                    &self.options.expectation,
                    &self.message.borrow(),
                    caption,
                );
                self.shutdown.set(Some(layout));
                place(BAR, layout.bar);
                place(IDCANCEL, layout.button);
            }
            drop(c);
            ReleaseDC(hwnd, dc);
        }
    }

    fn cancel(&self, hwnd: HWND) {
        let mut p = self.progress.get();
        let action = p.cancel();
        self.progress.set(p);
        match action {
            Action::Cancel => {
                unsafe {
                    EnableWindow(GetDlgItem(hwnd, IDCANCEL), 0);
                }
                self.cancelled.store(true, Ordering::Release);
            }
            Action::Close => unsafe {
                DestroyWindow(hwnd);
            },
            Action::None => (),
        }
    }

    fn render(&self, hwnd: HWND, dc: HDC) {
        unsafe {
            let mut r = RECT::default();
            if dc.is_null() || GetClientRect(hwnd, &mut r) == 0 || r.right <= 0 || r.bottom <= 0 {
                return;
            }
            let back = CreateCompatibleDC(dc);
            let bitmap = CreateCompatibleBitmap(dc, r.right, r.bottom);
            if !back.is_null() && !bitmap.is_null() {
                let old = SelectObject(back, bitmap);
                let dpi = if self.options.restart {
                    GetDpiForWindow(hwnd).max(96)
                } else {
                    96
                };
                let c = Canvas::from_hdc(back, dpi, Palette::new(self.options.dark));
                let p = self.progress.get();
                let message = self.message.borrow();
                if self.options.restart {
                    let note = match p.stage {
                        0..=2 => self.options.expectation.as_str(),
                        3 => &message,
                        _ => "",
                    };
                    paint::restart(&c, self.language, p, note, now());
                } else if let Some(layout) = self.shutdown.get() {
                    layout.draw(&c, self.language, p, &self.options, &message, now());
                }
                drop(c);
                BitBlt(dc, 0, 0, r.right, r.bottom, back, 0, 0, SRCCOPY);
                SelectObject(back, old);
            }
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            if !back.is_null() {
                DeleteDC(back);
            }
        }
    }

    fn apply(&self, hwnd: HWND, event: i32, value: i64, text: &str) -> bool {
        unsafe {
            match event {
                SHOW => {
                    if SetTimer(hwnd, 1, 250, None) == 0 {
                        return false;
                    }
                    ShowWindow(hwnd, SW_SHOWNORMAL);
                    SetFocus(GetDlgItem(hwnd, IDCANCEL));
                }
                HIDE => {
                    KillTimer(hwnd, 1);
                    ShowWindow(hwnd, SW_HIDE);
                }
                CLOSE => return DestroyWindow(hwnd) != 0,
                _ => {
                    let mut p = self.progress.get();
                    if !p.update(event, now(), value) {
                        return false;
                    }
                    self.progress.set(p);
                    if matches!(event, STAGE | FINISH) {
                        self.message.replace(text.to_owned());
                        // Keep the current stage available to screen readers
                        // even though the progress timeline is owner-drawn.
                        if self.options.restart {
                            let title =
                                format!("{} · {text}", self.language.text("RestartRemotePc"));
                            SetWindowTextW(hwnd, wide(&title).as_ptr());
                        } else {
                            SetWindowTextW(GetDlgItem(hwnd, BAR), wide(text).as_ptr());
                        }
                    }
                    if event == FINISH {
                        KillTimer(hwnd, 1);
                        self.step_bar.set(false);
                        EnableWindow(GetDlgItem(hwnd, IDCANCEL), 1);
                        if !self.options.restart {
                            let bar = GetDlgItem(hwnd, BAR);
                            SendMessageW(bar, PBM_SETMARQUEE, 0, 0);
                            SetWindowLongW(
                                bar,
                                GWL_STYLE,
                                GetWindowLongW(bar, GWL_STYLE) & !(PBS_MARQUEE as i32),
                            );
                            SendMessageW(bar, PBM_SETPOS, 100, 0);
                        }
                    }
                    if event != STAGE || !self.options.restart {
                        self.layout(hwnd);
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
            }
        }
        true
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(panel) = lookup(hwnd) else {
        return 0;
    };
    unsafe {
        match msg {
            WM_CLOSE => panel.cancel(hwnd),
            WM_COMMAND
                if w >> 16 == BN_CLICKED as usize
                    && matches!(w as i32, IDCANCEL | IDCLOSE | IDOK) =>
            {
                panel.cancel(hwnd);
            }
            WM_KEYDOWN if w == VK_ESCAPE as usize => panel.cancel(hwnd),
            WM_TIMER if w == 1 => {
                if panel.step_bar.get() {
                    SendDlgItemMessageW(hwnd, BAR, PBM_STEPIT, 0, 0);
                }
                InvalidateRect(hwnd, null(), 0);
            }
            WM_PAINT => {
                let mut info = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut info);
                panel.render(hwnd, dc);
                EndPaint(hwnd, &info);
            }
            WM_PRINTCLIENT => panel.render(hwnd, w as HDC),
            WM_DRAWITEM if matches!(w as i32, IDCANCEL | IDCLOSE) && l != 0 => {
                let draw = &*(l as *const DRAWITEMSTRUCT);
                let c = Canvas::from_hdc(
                    draw.hDC,
                    if panel.options.restart {
                        GetDpiForWindow(hwnd).max(96)
                    } else {
                        96
                    },
                    Palette::new(panel.options.dark),
                );
                paint::button(
                    &c,
                    draw,
                    w as i32 == IDCLOSE,
                    panel.shutdown.get(),
                    panel.hot.get() == draw.hwndItem,
                    panel.progress.get().button(panel.language),
                );
            }
            WM_ERASEBKGND => {}
            WM_NCHITTEST if panel.options.restart => {
                let mut point = POINT {
                    x: l as i16 as i32,
                    y: (l >> 16) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut point);
                let area = Rect(0, 0, 565, 29).scaled(GetDpiForWindow(hwnd));
                if PtInRect(&area, point) == 0 {
                    return 0;
                }
                SetWindowLongPtrW(hwnd, DWLP_MSGRESULT as i32, HTCAPTION as isize);
            }
            WM_GETMINMAXINFO if !panel.options.restart && l != 0 => {
                let min = &mut (*(l as *mut MINMAXINFO)).ptMinTrackSize;
                let b = Rect(0, 0, 530, 375).scaled((GetDpiForWindow(hwnd) * 96 / 120).max(96));
                min.x = b.right;
                min.y = b.bottom;
            }
            WM_SIZE if !panel.options.restart && w != SIZE_MINIMIZED as usize => panel.layout(hwnd),
            WM_DPICHANGED if l != 0 => {
                let r = &*(l as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                panel.layout(hwnd);
                InvalidateRect(hwnd, null(), 0);
            }
            WM_NCDESTROY => {
                PANELS.with_borrow_mut(|panels| panels.remove(&hwnd));
                if panel.progress.get().clock != super::Clock::Finished {
                    panel.cancelled.store(true, Ordering::Release);
                }
                return 0;
            }
            _ => return 0,
        }
        1
    }
}

unsafe extern "system" fn button_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        let owner = GetParent(hwnd);
        if let Some(panel) = lookup(owner) {
            match msg {
                WM_KEYDOWN if w == VK_ESCAPE as usize || w == VK_RETURN as usize => {
                    if l & (1 << 30) == 0 {
                        panel.cancel(owner);
                    }
                    return 0;
                }
                WM_MOUSEMOVE if panel.hot.replace(hwnd) != hwnd => {
                    let mut request = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut request);
                    InvalidateRect(hwnd, null(), 0);
                }
                WM_MOUSELEAVE if panel.hot.get() == hwnd => {
                    panel.hot.set(null_mut());
                    InvalidateRect(hwnd, null(), 0);
                }
                WM_NCDESTROY => {
                    RemoveWindowSubclass(hwnd, Some(button_proc), id);
                }
                _ => {}
            }
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}

pub(crate) fn open(owner: HWND, options: Options, cancelled: Arc<AtomicBool>) -> HWND {
    if !owner.is_null() && !crate::dialog::on_current_thread(owner) {
        return null_mut();
    }
    let Some(drawing) = Drawing::start() else {
        return null_mut();
    };
    let frame = if options.restart {
        0
    } else {
        WS_CAPTION | WS_SYSMENU | WS_THICKFRAME
    };
    let template = Template::new(WS_POPUP | WS_CLIPCHILDREN | frame, 0);
    let hwnd = unsafe {
        CreateDialogIndirectParamW(
            GetModuleHandleW(null()),
            &template.header,
            owner,
            Some(procedure),
            0,
        )
    };
    if hwnd.is_null() {
        return null_mut();
    }
    let panel = Rc::new(Panel {
        language: options.language.resolved(),
        options,
        progress: Cell::new(Progress {
            started: now(),
            ..Default::default()
        }),
        hot: Cell::new(null_mut()),
        message: RefCell::default(),
        shutdown: Cell::new(None),
        step_bar: Cell::new(false),
        cancelled,
        _drawing: drawing,
    });
    PANELS.with_borrow_mut(|panels| panels.insert(hwnd, panel.clone()));
    if !panel.initialize(hwnd, owner) {
        unsafe {
            DestroyWindow(hwnd);
        }
        return null_mut();
    }
    hwnd
}

pub(crate) fn update(hwnd: HWND, event: i32, value: i64, text: &str) -> bool {
    lookup(hwnd).is_some_and(|panel| panel.apply(hwnd, event, value, text))
}

pub(crate) fn is_open(hwnd: HWND) -> bool {
    lookup(hwnd).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_progress_routes_cancel_once_and_detaches_after_close() {
        for restart in [true, false] {
            let cancelled = Arc::new(AtomicBool::new(false));
            let options = Options {
                restart,
                expectation: "Fixture".into(),
                language: Language::French,
                dark: true,
            };
            unsafe {
                let hwnd = open(null_mut(), options, cancelled.clone());
                assert!(!hwnd.is_null());
                assert_eq!(IsWindowVisible(hwnd), 0);
                assert!(!GetDlgItem(hwnd, IDCANCEL).is_null());
                assert_eq!(GetDlgItem(hwnd, IDCLOSE).is_null(), !restart);
                assert_eq!(GetDlgItem(hwnd, BAR).is_null(), restart);
                if lookup(hwnd).unwrap().step_bar.get() {
                    use windows_sys::Win32::UI::Controls::PBM_GETPOS;
                    SendMessageW(hwnd, WM_TIMER, 1, 0);
                    assert_eq!(SendDlgItemMessageW(hwnd, BAR, PBM_GETPOS, 0, 0), 6);
                }
                SendMessageW(hwnd, WM_COMMAND, IDCANCEL as usize, 0);
                SendMessageW(hwnd, WM_CLOSE, 0, 0);
                assert!(cancelled.load(Ordering::Acquire));
                assert!(update(hwnd, FINISH, 0, ""));
                SendMessageW(hwnd, WM_CLOSE, 0, 0);
                assert!(!is_open(hwnd));
                assert!(lookup(hwnd).is_none());
            }
        }
    }
}
