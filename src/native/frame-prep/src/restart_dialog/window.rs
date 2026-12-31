use super::{Editor, Kind, Prompt, State, layout::*};
use crate::dialog::{Template, dark_caption, round_window, work_area};
use rd_desktop::draw::{CENTER, Canvas, Drawing, LEFT, Palette, Rect, Shape, WHITE, wide};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, SystemServices::SS_OWNERDRAW},
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, SetScrollInfo},
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi},
            Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const FILLED: u32 = WM_APP + 0x215;
const SHOWN: u32 = WM_APP + 0x216;
const CLEAR: i32 = 1;
const FOCUS: i32 = 2;

struct Dialog {
    prompt: Prompt,
    state: Cell<State>,
    panel: HWND,
    editor: Editor,
    parent: Cell<HWND>,
    root: Cell<HWND>,
    body: Cell<HWND>,
    dpi: Cell<u32>,
    offset: Cell<i32>,
    layout: RefCell<Layout>,
    arranging: Cell<bool>,
    result: Cell<isize>,
}

pub(super) fn show(owner: HWND, panel: HWND, prompt: Prompt, editor: Editor) -> i32 {
    let Some(_drawing) = Drawing::start() else {
        return -1;
    };
    let mut style = WS_POPUP | WS_CLIPCHILDREN | DS_CENTER as u32;
    if prompt.kind != Kind::Attended {
        style |= WS_CAPTION | WS_SYSMENU | DS_MODALFRAME as u32;
    }
    let template = Template::new(style, WS_EX_CONTROLPARENT);
    let dialog = Dialog {
        state: Cell::new(State::new(&prompt)),
        prompt,
        panel,
        editor,
        parent: Cell::default(),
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
            // Reparent only the existing masked panel on this same UI thread.
            let parent = GetParent(self.panel);
            if parent.is_null() || SetParent(self.panel, body).is_null() {
                return false;
            }
            self.parent.set(parent);
            if !self.arrange(true) {
                return false;
            }
            SendMessageW(hwnd, DM_SETDEFID, IDCANCEL as usize, 0);
            SetFocus(GetDlgItem(hwnd, IDCANCEL));
            self.update_editor(0)
        }
    }

    fn detach(&self) {
        let parent = self.parent.take();
        if !parent.is_null() {
            unsafe {
                ShowWindow(self.panel, SW_HIDE);
                SetParent(self.panel, parent);
            }
        }
    }

    fn update_editor(&self, action: i32) -> bool {
        let label = wide(self.state.get().label(&self.prompt));
        (self.editor)(self.root.get(), action, label.as_ptr()) == 1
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
        let attended = self.prompt.kind == Kind::Attended;
        unsafe {
            let anchor = if first { GetParent(hwnd) } else { hwnd };
            let Some(area) = work_area(anchor) else {
                return false;
            };
            let dpi = GetDpiForWindow(hwnd).max(96);
            self.dpi.set(dpi);
            let mut frame = RECT::default();
            if !attended {
                AdjustWindowRectExForDpi(
                    &mut frame,
                    GetWindowLongW(hwnd, GWL_STYLE) as u32,
                    0,
                    GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
                    dpi,
                );
            }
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
                Layout::measure(&c, dpi, &self.prompt, self.state.get(), limit, 0)
            };
            if layout.content > layout.viewport() {
                let c = self.canvas(dc);
                layout = Layout::measure(
                    &c,
                    dpi,
                    &self.prompt,
                    self.state.get(),
                    limit,
                    GetSystemMetricsForDpi(SM_CXVSCROLL, dpi),
                );
            }
            ReleaseDC(hwnd, dc);
            let (width, height) = (layout.width + extra.0, layout.height + extra.1);
            let mut at = RECT::default();
            GetWindowRect(anchor, &mut at);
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
            if attended {
                round_window(hwnd, width, height, self.px(16));
            }
            let edge = i32::from(attended);
            place(
                body,
                Rect(edge, layout.top, layout.width - edge * 2, layout.viewport()),
            );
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
            if !attended && self.prompt.kind == Kind::Restart {
                EnableWindow(GetDlgItem(body, ONCE), i32::from(self.prompt.available));
            }
            let s = self.state.get();
            EnableWindow(self.panel, i32::from(layout.field.is_some()));
            for (id, checked) in [(PIN, s.pin), (PASSWORD, !s.pin), (ONCE, s.expanded)] {
                SendDlgItemMessageW(body, id, BM_SETCHECK, usize::from(checked), 0);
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
                    PIN => (w!("BUTTON"), WS_TABSTOP | WS_GROUP | BS_RADIOBUTTON as u32),
                    PASSWORD => (w!("BUTTON"), BS_RADIOBUTTON as u32),
                    ONCE => (w!("BUTTON"), WS_TABSTOP | BS_CHECKBOX as u32),
                    CLOSE => (w!("BUTTON"), BS_OWNERDRAW as u32),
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
                if child.is_null()
                    || matches!(item.id, PIN | PASSWORD | ONCE)
                        && SetWindowSubclass(
                            child,
                            Some(choice_proc),
                            item.id as usize,
                            self as *const Self as usize,
                        ) == 0
                {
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
            if let Some(Rect(x, y, w, h)) = l.field {
                place(self.panel, Rect(x, y - top, w, h));
                SetWindowPos(
                    self.panel,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            } else {
                ShowWindow(self.panel, SW_HIDE);
            }
            InvalidateRect(body, null(), 0);
        }
    }

    fn next(&self, id: i32) -> bool {
        let mut s = self.state.get();
        match id {
            CHANGE | ONCE => s.toggle(&self.prompt),
            PIN | PASSWORD if s.expanded && s.pin != (id == PIN) => {
                s.pin = id == PIN;
                s.filled = false;
            }
            _ => return true,
        }
        self.state.set(s);
        if !self.update_editor(CLEAR) || !self.arrange(false) {
            return false;
        }
        if s.expanded && matches!(id, CHANGE | ONCE) {
            let top = {
                let l = self.layout.borrow();
                l.content - l.viewport()
            };
            self.scroll_to(top);
            return self.update_editor(FOCUS);
        }
        true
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
            for &r in &l.rules {
                c.fill(r, if dark { 0x606060 } else { 0xbec7ce });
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
        if let Some(close) = l.item(CLOSE) {
            c.fill(Rect(0, 0, l.width, l.top), close.fill);
            c.text(
                Rect(self.px(11), 0, close.bounds.0 - self.px(15), l.top),
                self.prompt.title(),
                close.font,
                false,
                l.base,
                LEFT,
            );
            c.fill(
                Rect(0, y, l.width, l.footer),
                if dark { 0x272727 } else { 0xebf1f6 },
            );
            Shape::new(&c, 0, 0, 1., if dark { 0x5c5d60 } else { 0x98a6b5 }, 1.).round(
                [0.6, 0.6, l.width as f32 - 1.2, l.height as f32 - 1.2],
                self.px(8) as f32,
                None,
                true,
            );
            c.fill(
                Rect(0, y, l.width, 1),
                if dark { 0x383838 } else { 0xccd5dd },
            );
        } else {
            c.fill(Rect(0, y, l.width, 1), c.colors.border);
        }
    }
}

impl Dialog {
    fn draw(&self, id: i32, dc: HDC, focus: bool, pressed: bool) {
        let l = self.layout.borrow();
        let Some(i) = l.item(id) else { return };
        let c = self.canvas(dc);
        let s = self.state.get();
        let w = i.bounds.2;
        let h = i.bounds.3;
        let b = Rect(0, 0, w, h);
        let ink = i.ink;
        let scale = self.dpi.get() as f32 / 96.;
        let px = |n| self.px(n);
        let attended = self.prompt.kind == Kind::Attended;
        if matches!(id, CONFIRM | IDCANCEL) && (!attended || id == CONFIRM) {
            let background = match (attended, self.prompt.dark) {
                (true, true) => 0x272727,
                (true, false) => 0xebf1f6,
                _ => l.background,
            };
            c.fill(b, background);
            c.round(
                b,
                px(if attended { 2 } else { 6 }) as f32,
                i.fill,
                (id == IDCANCEL).then_some(c.colors.border),
            );
        } else {
            c.fill(b, i.fill);
        }
        match id {
            CLOSE => {
                let center = (w / 2, h / 2);
                let g = Shape::new(&c, center.0, center.1, scale, ink, 0.8);
                g.line(-4.5, -4.5, 4.5, 4.5);
                g.line(-4.5, 4.5, 4.5, -4.5);
            }
            CHANGE => {
                let x = w - px(13);
                let y = h / 2;
                let d = if s.expanded { -1. } else { 1. };
                c.text(
                    Rect(px(7), 0, w - px(19), h),
                    &i.text,
                    i.font,
                    false,
                    ink,
                    LEFT,
                );
                Shape::new(&c, x, y, scale, ink, 1.6).polyline(&[
                    (0., -2. * d),
                    (4., 2. * d),
                    (8., -2. * d),
                ]);
            }
            PIN | PASSWORD => {
                let y = (h - px(16)) / 2;
                {
                    let g = Shape::new(&c, px(1), y, scale, ink, 1.2);
                    if (id == PIN) == s.pin {
                        g.disc([0., 0., 16., 16.], TEAL);
                        g.disc([5., 5., 6., 6.], WHITE);
                    }
                    g.ellipse(0., 0., 16., 16.);
                }
                c.text(
                    Rect(px(26), 0, w - px(26), h),
                    &i.text,
                    i.font,
                    false,
                    ink,
                    LEFT,
                );
            }
            ONCE => {
                let y = (h - px(24)) / 2;
                let ring = if s.expanded {
                    0x0099a5
                } else if self.prompt.dark {
                    c.colors.muted
                } else {
                    0x677c89
                };
                Shape::new(&c, 0, y, scale, ring, 1.).round(
                    [0.5, 0.5, 23., 23.],
                    4.,
                    s.expanded.then_some(ring),
                    true,
                );
                if s.expanded {
                    Shape::new(&c, 0, y, scale, WHITE, 2.).polyline(&[
                        (5., 12.),
                        (10., 17.),
                        (19., 7.),
                    ]);
                }
                c.text(
                    Rect(px(44), 0, w - px(44), h),
                    &i.text,
                    i.font,
                    false,
                    if self.prompt.available {
                        ink
                    } else {
                        c.colors.muted
                    },
                    LEFT,
                );
            }
            CONFIRM | IDCANCEL => {
                if id == IDCANCEL && attended {
                    let edge = if self.prompt.dark { 0xf0f0f0 } else { 0x737b85 };
                    Shape::new(&c, 0, 0, 1., edge, 1.35 * scale).round(
                        [1., 1., w as f32 - 2., h as f32 - 2.],
                        1.3 * scale,
                        None,
                        true,
                    );
                }
                c.text(
                    Rect(0, i32::from(pressed), w, h),
                    &i.text,
                    i.font,
                    false,
                    ink,
                    CENTER,
                );
            }
            _ => {
                let height = c.measure(&i.text, i.font, i.bold, w).1;
                c.text(
                    Rect(0, (h - height).max(0) / 2, w, h),
                    &i.text,
                    i.font,
                    i.bold,
                    ink,
                    DT_WORDBREAK,
                );
            }
        }
        if focus {
            unsafe {
                DrawFocusRect(dc, &b.inset(3, 3).scaled(96));
            }
        }
    }

    fn finish(&self, confirm: bool) {
        let result = if confirm {
            self.state.get().choice(&self.prompt)
        } else {
            0
        };
        self.result.set(result);
        self.detach();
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

// Retain the native radio/check button semantics. NM_CUSTOMDRAW is not
// delivered by the classic controls on all desktops.
unsafe extern "system" fn choice_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    data: usize,
) -> isize {
    unsafe {
        match msg {
            WM_PAINT | WM_PRINTCLIENT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = if msg == WM_PAINT {
                    BeginPaint(hwnd, &mut ps)
                } else {
                    w as HDC
                };
                if !dc.is_null() {
                    let focus = GetFocus() == hwnd
                        && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) & UISF_HIDEFOCUS as isize == 0;
                    (&*(data as *const Dialog)).draw(id as i32, dc, focus, false);
                }
                if msg == WM_PAINT {
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            WM_ERASEBKGND => return 1,
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(choice_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}

// Both the modal window and its scrollable child run on the calling thread.
// No mutable borrow is retained across a call to the managed editor.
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
            WM_DESTROY if !body => d.detach(),
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                return 0;
            }
            WM_CLOSE => d.finish(false),
            WM_SHOWWINDOW if !body && w != 0 => {
                PostMessageW(hwnd, SHOWN, 0, 0);
                return 0;
            }
            SHOWN if !body && d.state.get().expanded => {
                let top = {
                    let l = d.layout.borrow();
                    l.content - l.viewport()
                };
                d.scroll_to(top);
                if !d.update_editor(FOCUS) {
                    EndDialog(hwnd, -1);
                }
            }
            WM_COMMAND if w >> 16 == BN_CLICKED as usize => {
                let id = w as u16 as i32;
                match id {
                    IDCANCEL | IDOK | CLOSE => d.finish(false),
                    CONFIRM if !body && l != 0 && l as HWND == GetDlgItem(hwnd, id) => {
                        d.finish(true)
                    }
                    ONCE | CHANGE | PIN | PASSWORD
                        if body && l != 0 && l as HWND == GetDlgItem(hwnd, id) =>
                    {
                        if !d.next(id) {
                            EndDialog(d.root.get(), -1);
                        }
                    }
                    _ => return 0,
                }
            }
            FILLED if !body => {
                let mut s = d.state.get();
                if s.expanded && s.filled != (w != 0) {
                    s.filled = w != 0;
                    d.state.set(s);
                    if d.prompt.kind == Kind::Attended
                        && d.prompt.saved_pin.is_none()
                        && !d.arrange(false)
                    {
                        EndDialog(hwnd, -1);
                    }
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
            WM_NCHITTEST if !body && d.prompt.kind == Kind::Attended => {
                let mut point = POINT {
                    x: l as i16 as i32,
                    y: (l >> 16) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut point);
                if point.y >= d.px(32) || point.x >= d.layout.borrow().width - d.px(35) {
                    return 0;
                }
                SetWindowLongPtrW(hwnd, DWLP_MSGRESULT as i32, HTCAPTION as isize);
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
