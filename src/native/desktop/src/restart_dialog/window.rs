use super::{Prompt, layout::*};
use crate::dialog::{Template, dark_caption, work_area};
use crate::draw::{CENTER, Canvas, Drawing, Palette, Rect, wide};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, SystemServices::SS_OWNERDRAW},
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, SetScrollInfo},
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi},
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

struct Dialog {
    prompt: Prompt,
    root: Cell<HWND>,
    body: Cell<HWND>,
    dpi: Cell<u32>,
    offset: Cell<i32>,
    layout: RefCell<Layout>,
    arranging: Cell<bool>,
    result: Cell<isize>,
}

pub(super) fn show(owner: HWND, prompt: Prompt) -> i32 {
    let Some(_drawing) = Drawing::start() else {
        return -1;
    };
    let style = WS_POPUP
        | WS_CLIPCHILDREN
        | DS_CENTER as u32
        | WS_CAPTION
        | WS_SYSMENU
        | DS_MODALFRAME as u32;
    let template = Template::new(style, WS_EX_CONTROLPARENT);
    let dialog = Dialog {
        prompt,
        root: Cell::default(),
        body: Cell::default(),
        dpi: Cell::new(96),
        offset: Cell::default(),
        layout: RefCell::default(),
        arranging: Cell::new(false),
        result: Cell::new(0),
    };
    let result = unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            &template.header,
            owner,
            Some(proc),
            (&raw const dialog) as isize,
        )
    };
    if result < 0 {
        -1
    } else if result == dialog.result.get() {
        result as i32
    } else {
        0
    }
}

fn place(hwnd: HWND, r: Rect) {
    unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            r.0,
            r.1,
            r.2,
            r.3,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

impl Dialog {
    fn px(&self, n: i32) -> i32 {
        scale(n, self.dpi.get())
    }

    fn canvas(&self, dc: HDC) -> Canvas {
        // The layout is already measured in physical pixels.
        unsafe { Canvas::from_hdc(dc, 96, Palette::new(self.prompt.dark)) }
    }

    fn initialize(&self, hwnd: HWND) -> bool {
        self.root.set(hwnd);
        unsafe {
            SetWindowTextW(hwnd, wide(self.prompt.title()).as_ptr());
            dark_caption(hwnd, self.prompt.dark);
            let template = Template::new(
                WS_CHILD | WS_CLIPCHILDREN | WS_VSCROLL | DS_CONTROL as u32,
                WS_EX_CONTROLPARENT,
            );
            let body = CreateDialogIndirectParamW(
                GetModuleHandleW(null()),
                &template.header,
                hwnd,
                Some(proc),
                self as *const Self as isize,
            );
            if body.is_null() {
                return false;
            }
            self.body.set(body);
            if !self.arrange(true) {
                return false;
            }
            SendMessageW(hwnd, DM_SETDEFID, IDCANCEL as usize, 0);
            SetFocus(GetDlgItem(hwnd, IDCANCEL));
            true
        }
    }

    fn arrange(&self, first: bool) -> bool {
        if self.arranging.replace(true) {
            return true;
        }
        let ok = self.layout_window(first);
        self.arranging.set(false);
        ok
    }

    fn layout_window(&self, first: bool) -> bool {
        let hwnd = self.root.get();
        let body = self.body.get();
        unsafe {
            let anchor = if first { GetParent(hwnd) } else { hwnd };
            let Some(area) = work_area(anchor) else {
                return false;
            };
            let dpi = GetDpiForWindow(hwnd).max(96);
            self.dpi.set(dpi);
            let mut frame = RECT::default();
            AdjustWindowRectExForDpi(
                &mut frame,
                GetWindowLongW(hwnd, GWL_STYLE) as u32,
                0,
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
                dpi,
            );
            let extra = (frame.right - frame.left, frame.bottom - frame.top);
            let limit = (
                area.right - area.left - extra.0,
                area.bottom - area.top - extra.1,
            );
            if limit.0 < self.px(290) || limit.1 < self.px(160) {
                return false;
            }
            let dc = GetDC(hwnd);
            if dc.is_null() {
                return false;
            }
            let mut layout = {
                let c = self.canvas(dc);
                Layout::measure(&c, dpi, &self.prompt, limit, 0)
            };
            if layout.content > layout.viewport() {
                let c = self.canvas(dc);
                layout = Layout::measure(
                    &c,
                    dpi,
                    &self.prompt,
                    limit,
                    GetSystemMetricsForDpi(SM_CXVSCROLL, dpi),
                );
            }
            ReleaseDC(hwnd, dc);
            let (width, height) = (layout.width + extra.0, layout.height + extra.1);
            let mut at = area;
            if !anchor.is_null() {
                GetWindowRect(anchor, &mut at);
            }
            let (x, y) = if first {
                (
                    (at.left + at.right - width) / 2,
                    (at.top + at.bottom - height) / 2,
                )
            } else {
                (at.left, at.top)
            };
            let old = self.layout.replace(layout);
            let layout = self.layout.borrow();
            SetWindowPos(
                hwnd,
                null_mut(),
                x.clamp(area.left, area.right - width),
                y.clamp(area.top, area.bottom - height),
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            place(body, Rect(0, 0, layout.width, layout.viewport()));
            for item in &old.items {
                if layout.item(item.id).is_none() {
                    ShowWindow(GetDlgItem(body, item.id), SW_HIDE);
                }
            }
            for item in &layout.items {
                let parent = if item.outer() { hwnd } else { body };
                if !self.ensure_control(parent, item) {
                    return false;
                }
            }
            self.scroll_to(self.offset.get());
            InvalidateRect(hwnd, null(), 0);
            true
        }
    }

    fn ensure_control(&self, parent: HWND, item: &Item) -> bool {
        unsafe {
            let mut child = GetDlgItem(parent, item.id);
            let text = wide(&item.text);
            if child.is_null() {
                let (class, style) = match item.id {
                    id if id < LABEL => (w!("BUTTON"), WS_TABSTOP | WS_GROUP | BS_OWNERDRAW as u32),
                    _ => (w!("STATIC"), SS_OWNERDRAW),
                };
                child = CreateWindowExW(
                    0,
                    class,
                    text.as_ptr(),
                    WS_CHILD | style,
                    0,
                    0,
                    0,
                    0,
                    parent,
                    item.id as _,
                    GetModuleHandleW(null()),
                    null(),
                );
                if child.is_null() {
                    return false;
                }
            } else {
                SetWindowTextW(child, text.as_ptr());
            }
            if item.outer() {
                place(child, item.bounds)
            }
            InvalidateRect(child, null(), 0);
            true
        }
    }

    fn scroll_to(&self, requested: i32) {
        let body = self.body.get();
        let l = self.layout.borrow();
        let top = requested.clamp(0, (l.content - l.viewport()).max(0));
        self.offset.set(top);
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMax: l.content - 1,
            nPage: l.viewport() as u32,
            nPos: top,
            ..Default::default()
        };
        unsafe {
            SetScrollInfo(body, SB_VERT, &info, 1);
            for item in l.items.iter().filter(|i| !i.outer()) {
                let Rect(x, y, w, h) = item.bounds;
                place(GetDlgItem(body, item.id), Rect(x, y - top, w, h));
            }
            InvalidateRect(body, null(), 0);
        }
    }

    fn background(&self, body: bool, dc: HDC) {
        let l = self.layout.borrow();
        let c = self.canvas(dc);
        let dark = self.prompt.dark;
        if body {
            c.fill(Rect(0, 0, l.width, l.viewport()), l.background);
            let old = unsafe { SaveDC(dc) };
            unsafe {
                OffsetViewportOrgEx(dc, 0, -self.offset.get(), null_mut());
            }
            if let Some((r, key, ink)) = l.icon {
                c.glyph(r, key, ink);
            }
            if let Some(notice) = l.notice {
                c.round(
                    notice,
                    self.px(5) as f32,
                    if dark { c.colors.input } else { 0xf8fdfd },
                    Some(c.colors.border),
                );
            }
            unsafe {
                RestoreDC(dc, old);
            }
            return;
        }
        c.fill(Rect(0, 0, l.width, l.height), l.background);
        let y = l.height - l.footer;
        c.fill(Rect(0, y, l.width, 1), c.colors.border);
    }

    fn draw(&self, id: i32, dc: HDC, focus: bool, pressed: bool) {
        let l = self.layout.borrow();
        let Some(i) = l.item(id) else { return };
        let c = self.canvas(dc);
        let w = i.bounds.2;
        let h = i.bounds.3;
        let b = Rect(0, 0, w, h);
        if i.outer() {
            c.fill(b, l.background);
            c.round(
                b,
                self.px(6) as f32,
                i.fill,
                (id == IDCANCEL).then_some(c.colors.border),
            );
            c.text(
                Rect(0, i32::from(pressed), w, h),
                &i.text,
                i.font,
                false,
                i.ink,
                CENTER,
            );
        } else {
            c.fill(b, i.fill);
            let height = c.measure(&i.text, i.font, i.bold, w).1;
            c.text(
                Rect(0, (h - height).max(0) / 2, w, h),
                &i.text,
                i.font,
                i.bold,
                i.ink,
                DT_WORDBREAK,
            );
        }
        if focus {
            unsafe {
                DrawFocusRect(dc, &b.inset(3, 3).scaled(96));
            }
        }
    }

    fn finish(&self, confirm: bool) {
        let result = isize::from(confirm);
        self.result.set(result);
        unsafe {
            EndDialog(self.root.get(), result);
        }
    }

    fn scroll(&self, cmd: i32) {
        let mut info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL,
            ..Default::default()
        };
        if unsafe { GetScrollInfo(self.body.get(), SB_VERT, &mut info) } == 0 {
            return;
        }
        self.scroll_to(match cmd {
            SB_LINEUP => info.nPos - self.px(25),
            SB_LINEDOWN => info.nPos + self.px(25),
            SB_PAGEUP => info.nPos - info.nPage as i32,
            SB_PAGEDOWN => info.nPos + info.nPage as i32,
            SB_TOP => 0,
            SB_BOTTOM => info.nMax,
            SB_THUMBTRACK | SB_THUMBPOSITION => info.nTrackPos,
            _ => return,
        });
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    unsafe {
        let slot = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if msg == WM_INITDIALOG && slot == 0 {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, l);
            let d = &*(l as *const Dialog);
            if d.root.get().is_null() && !d.initialize(hwnd) {
                EndDialog(hwnd, -1);
            }
            return 0;
        }
        let Some(d) = (slot as *const Dialog).as_ref() else {
            return 0;
        };
        let body = hwnd != d.root.get();
        match msg {
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                return 0;
            }
            WM_CLOSE => d.finish(false),
            WM_COMMAND if w >> 16 == BN_CLICKED as usize => {
                let id = w as u16 as i32;
                match id {
                    IDCANCEL | IDOK => d.finish(false),
                    CONFIRM if !body && l != 0 && l as HWND == GetDlgItem(hwnd, id) => {
                        d.finish(true)
                    }
                    _ => return 0,
                }
            }
            WM_DPICHANGED if !body && l != 0 && !d.body.get().is_null() => {
                let r = &*(l as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE,
                );
                if !d.arrange(false) {
                    EndDialog(hwnd, -1);
                }
            }
            WM_VSCROLL => d.scroll(w as u16 as i32),
            WM_MOUSEWHEEL => {
                let delta = (w >> 16) as i16 as i32;
                d.scroll_to(d.offset.get() - delta * d.px(50) / 120);
            }
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                if !dc.is_null() {
                    d.background(body, dc);
                }
                EndPaint(hwnd, &ps);
            }
            WM_PRINTCLIENT if w != 0 => d.background(body, w as HDC),
            WM_DRAWITEM if l != 0 => {
                let item = &*(l as *const DRAWITEMSTRUCT);
                d.draw(
                    item.CtlID as i32,
                    item.hDC,
                    item.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS,
                    item.itemState & ODS_SELECTED != 0,
                );
            }
            _ => return 0,
        }
        1
    }
}
