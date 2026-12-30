//! Presentation only. The signed modal owner retains the catalog, identity,
//! job checks, prompts and handlers. The DLL only returns UI notifications.
mod application;
mod modal;
mod paint;
use crate::paint::{Bounds, wide};
use application::*;
use serde::Deserialize;
use std::{
    cell::{Cell, RefCell},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{null, null_mut},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};
use windows_sys::Win32::UI::Controls::{
    ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::Threading::{GetCurrentProcessId, GetCurrentThreadId},
        UI::{
            Controls::{
                DRAWITEMSTRUCT, ODS_COMBOBOXEDIT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED,
                TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_UPDATETIPTEXTW,
                TTS_NOPREFIX, TTTOOLINFOW, WM_MOUSELEAVE,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::*,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const TITLE: usize = 0;
const TARGET: usize = 1;
const DISMISS: usize = 2;
const FIRST: usize = 3;
const SECOND: usize = 4;
const HEADING: usize = 5;
const IDENTITY: usize = 6;
const CAPTION: usize = 7;
const CHOICE: usize = 8;
const VERSION_LABEL: usize = 9;
const VERSION: usize = 10;
const HINT: usize = 11;
const STATUS: usize = 12;
const CLOSE: usize = 13;
const PRIMARY: usize = 14;
const BASIC: usize = 15;
const N: usize = VERIFIED + 1;
const ID: usize = 1100;
const FAILURE: u64 = 0;
const IDLE: u64 = 1;
const CANCEL: u64 = 2;
const PICK: u64 = 5;
const MAX_SIZE: usize = 4 * 1024 * 1024;

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
struct Display {
    title: String,
    target: String,
    close: String,
    first: String,
    second: String,
    heading: String,
    identity: String,
    caption: String,
    version_label: String,
    version: String,
    hint: String,
    action: String,
    status: String,
    detail: String,
    options: Vec<String>,
    selected: usize,
    debugger: bool,
    busy: bool,
    can_choose: bool,
    can_submit: bool,
    failed: bool,
    done: bool,
    dark: bool,
    high_contrast: bool,
    add: Option<Application>,
}

impl Display {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let view: Self = serde_json::from_slice(bytes).ok()?;
        let ok = |s: &str| !s.contains('\0') && s.encode_utf16().count() < 32768;
        let valid = if let Some(add) = &view.add {
            view.options.is_empty() && add.valid(&view, ok)
        } else {
            view.options.len() <= 32767
                && view.selected < view.options.len()
                && (!view.debugger || view.options.len() == 2)
        };
        (valid
            && (!view.busy || !view.can_submit && !view.can_choose)
            && !view.close.is_empty()
            && !view.action.is_empty()
            && (0..N).all(|i| ok(view.caption(i)))
            && ok(&view.detail)
            && view.options.iter().all(|item| ok(item)))
        .then_some(view)
    }
    fn caption(&self, i: usize) -> &str {
        match i {
            TITLE => &self.title,
            TARGET => &self.target,
            DISMISS => &self.close,
            CLOSE => self.add.as_ref().map_or(&self.close, |a| &a.secondary),
            FIRST => &self.first,
            SECOND => &self.second,
            HEADING => &self.heading,
            IDENTITY => &self.identity,
            CAPTION => &self.caption,
            CHOICE => self.options.get(self.selected).map_or("", String::as_str),
            VERSION_LABEL => &self.version_label,
            VERSION => &self.version,
            HINT => &self.hint,
            STATUS => &self.status,
            PRIMARY => &self.action,
            _ => self.add.as_ref().map_or("", |a| a.caption(i, &self.first)),
        }
    }
    fn enabled(&self, i: usize) -> bool {
        match i {
            FIRST | SECOND | QUERY | SEARCH | RESULTS => !self.busy,
            CLOSE if self.reviewing() => !self.busy,
            CHOICE => !self.busy && self.can_choose,
            PRIMARY => !self.busy && self.can_submit,
            _ => true,
        }
    }
    fn event(&self, i: usize, index: usize) -> Option<u64> {
        if !self.enabled(i) || !self.visible(i) {
            return None;
        }
        match i {
            CLOSE if self.reviewing() => Some(BACK),
            DISMISS | CLOSE => Some(CANCEL),
            FIRST => Some(3),
            SECOND => Some(4),
            CHOICE if index < self.options.len() => Some(PICK | ((index as u64) << 32)),
            PRIMARY => Some(6),
            SEARCH => Some(FIND),
            _ => None,
        }
    }
}
fn button(i: usize) -> bool {
    matches!(i, DISMISS | FIRST | SECOND | CLOSE | PRIMARY | SEARCH)
}

struct Dialog {
    host: HWND,
    surface: Cell<HWND>,
    children: Cell<[HWND; N]>,
    tips: Cell<HWND>,
    tip_text: RefCell<[Vec<u16>; 5]>,
    edit: Option<Edit>,
    current: RefCell<Rc<Display>>,
    layout: Cell<paint::Layout>,
    _graphics: paint::Graphics,
    updating: Cell<bool>,
    hot: Cell<usize>,
    pending: Cell<u64>,
}

thread_local! {
    static VIEWS:RefCell<Vec<(u64,Rc<Dialog>)>> = const { RefCell::new(Vec::new()) };
}
static NEXT: AtomicU64 = AtomicU64::new(1);

fn lookup(token: u64) -> Option<Rc<Dialog>> {
    VIEWS
        .try_with(|v| {
            v.try_borrow()
                .ok()?
                .iter()
                .find(|e| e.0 == token)
                .map(|e| e.1.clone())
        })
        .ok()
        .flatten()
}
fn local(hwnd: HWND) -> bool {
    let mut pid = 0;
    unsafe {
        !hwnd.is_null()
            && GetWindowThreadProcessId(hwnd, &mut pid) == GetCurrentThreadId()
            && pid == GetCurrentProcessId()
    }
}
fn remove(token: u64) -> bool {
    let view = VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        let i = views.iter().position(|v| v.0 == token)?;
        Some(views.swap_remove(i).1)
    });
    let Some(view) = view else { return false };
    let root = view.surface.take();
    // A popup tooltip can be owned by the top-level modal HWND. Tear it
    // down while the display strings and their target controls still exist.
    unsafe {
        let tips = view.tips.take();
        if local(tips) {
            let owner = GetWindow(tips, GW_OWNER);
            if owner == view.host || owner == root && !root.is_null() {
                DestroyWindow(tips);
            }
        }
    }
    if root.is_null() {
        return true;
    }
    unsafe { local(root) && GetParent(root) == view.host && DestroyWindow(root) != 0 }
}

impl Dialog {
    fn open(host: HWND, owner: HWND, d: Rc<Display>) -> Option<u64> {
        // Only attach to an empty, same-UI-thread host before it is shown.
        if !local(host)
            || !local(owner)
            || host == owner
            || unsafe { IsWindowVisible(host) != 0 || !GetWindow(host, GW_CHILD).is_null() }
        {
            return None;
        }
        let graphics = paint::Graphics::start()?;
        let layout = paint::Layout::for_owner(owner, &d)?;
        let edit = if d.add.is_some() {
            Some(Edit::new(layout)?)
        } else {
            None
        };
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        if token == 0 || token > usize::MAX as u64 {
            return None;
        }
        let view = Rc::new(Self {
            host,
            surface: Cell::default(),
            children: Cell::new([null_mut(); N]),
            tips: Cell::default(),
            tip_text: RefCell::default(),
            edit,
            current: RefCell::new(d.clone()),
            layout: Cell::new(layout),
            _graphics: graphics,
            updating: Cell::new(true),
            hot: Cell::new(N),
            pending: Cell::new(IDLE),
        });
        VIEWS.with(|v| v.borrow_mut().push((token, view.clone())));
        if view.create(token) && view.present(d, true) {
            Some(token)
        } else {
            remove(token);
            None
        }
    }

    fn create(&self, token: u64) -> bool {
        let Bounds(x, y, w, h) = self.layout.get().frame;
        unsafe {
            if InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            }) == 0
            {
                return false;
            }
            if SetWindowPos(
                self.host,
                null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            ) == 0
            {
                return false;
            }
            let surface = CreateWindowExW(
                WS_EX_CONTROLPARENT,
                w!("STATIC"),
                null(),
                WS_CHILD | WS_CLIPCHILDREN,
                0,
                0,
                w,
                h,
                self.host,
                null_mut(),
                null_mut(),
                null(),
            );
            if surface.is_null() {
                return false;
            }
            self.surface.set(surface);
            if SetWindowSubclass(surface, Some(procedure), ID + N, token as usize) == 0 {
                return false;
            }
            let mut children = [null_mut(); N];
            for i in self.current.borrow().indices() {
                let child = &mut children[i];
                let (class, style) = if button(i) {
                    (w!("BUTTON"), BS_OWNERDRAW as u32 | WS_TABSTOP)
                } else if i == CHOICE {
                    (
                        w!("COMBOBOX"),
                        (CBS_HASSTRINGS | CBS_OWNERDRAWFIXED | CBS_DROPDOWNLIST) as u32
                            | WS_TABSTOP
                            | WS_VSCROLL,
                    )
                } else if i == QUERY {
                    (w!("EDIT"), ES_AUTOHSCROLL as u32 | WS_TABSTOP)
                } else if i == RESULTS {
                    (
                        w!("LISTBOX"),
                        (LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT | LBS_NOTIFY)
                            as u32
                            | WS_TABSTOP
                            | WS_VSCROLL,
                    )
                } else {
                    (w!("STATIC"), 0x0d | 0x80 | 0x100)
                }; // SS_OWNERDRAW | SS_NOPREFIX | SS_NOTIFY
                *child = CreateWindowExW(
                    0,
                    class,
                    null(),
                    WS_VISIBLE | WS_CHILD | style,
                    0,
                    0,
                    1,
                    1,
                    surface,
                    (ID + i) as HMENU,
                    null_mut(),
                    null(),
                );
                if child.is_null()
                    || ((button(i) || matches!(i, CHOICE | QUERY | RESULTS))
                        && SetWindowSubclass(*child, Some(procedure), ID + i, token as usize) == 0)
                {
                    return false;
                }
            }
            self.children.set(children);
            let tips = CreateWindowExW(
                WS_EX_TOPMOST,
                TOOLTIPS_CLASSW,
                null(),
                WS_POPUP | TTS_NOPREFIX,
                0,
                0,
                0,
                0,
                surface,
                null_mut(),
                null_mut(),
                null(),
            );
            self.tips.set(tips);
            !tips.is_null()
        }
    }

    fn valid(&self) -> bool {
        let root = self.surface.get();
        unsafe {
            local(root)
                && GetParent(root) == self.host
                && self.current.borrow().indices().all(|i| {
                    let h = self.children.get()[i];
                    local(h) && GetParent(h) == root
                })
        }
    }
    fn present(&self, d: Rc<Display>, initial: bool) -> bool {
        if !self.valid() || self.pending.get() == FAILURE {
            return false;
        }
        let old = self.current.borrow().clone();
        if old.add.is_some() != d.add.is_some() {
            return false;
        }
        // A theme refresh can race a user edit before the host consumes
        // CHANGED. Keep the edit and the old rows disabled until it does.
        if self.pending.get() == CHANGED {
            return true;
        }
        if !initial && *d == *old && !self.edit.as_ref().is_some_and(|e| e.dirty.get()) {
            return true;
        }
        self.updating.set(true);
        // Never replay a queued click or selection after a change of state.
        if self.pending.get() != CANCEL {
            self.pending.set(IDLE)
        }
        let surface = self.surface.get();
        let children = self.children.get();
        let combo = children[CHOICE];
        let mut layout = self.layout.get();
        if !initial && !layout.reflow(&d) {
            return false;
        }
        self.layout.set(layout);
        self.current.replace(d.clone());
        unsafe {
            if let Some(add) = &d.add {
                if !self.refresh_page(add, old.add.as_ref().unwrap(), initial) {
                    return false;
                }
            } else if initial || old.options != d.options || old.debugger != d.debugger {
                SendMessageW(combo, CB_SHOWDROPDOWN, 0, 0);
                SendMessageW(combo, CB_RESETCONTENT, 0, 0);
                for (i, caption) in d.options.iter().enumerate() {
                    if SendMessageW(combo, CB_ADDSTRING, 0, wide(caption).as_ptr() as isize)
                        != i as isize
                    {
                        return false;
                    }
                }
            }
            if d.add.is_none()
                && SendMessageW(combo, CB_SETCURSEL, d.selected, 0) != d.selected as isize
            {
                return false;
            }
            for i in d.indices() {
                let child = children[i];
                if !matches!(i, CHOICE | QUERY | RESULTS)
                    && (initial || old.caption(i) != d.caption(i))
                    && SetWindowTextW(child, wide(d.caption(i)).as_ptr()) == 0
                {
                    return false;
                }
                if initial || old.enabled(i) != d.enabled(i) || d.add.is_some() && i == PRIMARY {
                    EnableWindow(child, d.enabled(i) as i32);
                }
                if d.add.is_some() && (initial || old.visible(i) != d.visible(i)) {
                    ShowWindow(child, if d.visible(i) { SW_SHOWNA } else { SW_HIDE });
                }
                let Bounds(x, y, w, mut h) = layout.controls[i];
                if i == CHOICE {
                    let item = layout.item;
                    if SendMessageW(child, CB_SETITEMHEIGHT, 0, item as isize) < 0
                        || SendMessageW(child, CB_SETITEMHEIGHT, usize::MAX, item as isize) < 0
                    {
                        return false;
                    }
                    h += item * 8;
                }
                if SetWindowPos(child, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) == 0 {
                    return false;
                }
            }
            for (index, (i, text)) in d.tooltips().enumerate() {
                let mut utf16 = wide(text);
                let mut t = TTTOOLINFOW {
                    // Version 2 size is also accepted by controls without a v6 manifest.
                    cbSize: std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32,
                    uFlags: TTF_SUBCLASS | TTF_IDISHWND,
                    hwnd: surface,
                    uId: children[i] as usize,
                    lpszText: utf16.as_mut_ptr(),
                    ..Default::default()
                };
                if SendMessageW(
                    self.tips.get(),
                    if initial {
                        TTM_ADDTOOLW
                    } else {
                        TTM_UPDATETIPTEXTW
                    },
                    0,
                    (&mut t as *mut TTTOOLINFOW) as isize,
                ) == 0
                    && initial
                {
                    return false;
                }
                self.tip_text.borrow_mut()[index] = utf16;
            }
            self.updating.set(false);
            if initial {
                ShowWindow(surface, SW_SHOWNA);
            }
            RedrawWindow(
                surface,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ALLCHILDREN,
            ) != 0
                && self.pending.get() != FAILURE
        }
    }
    fn event(&self, action: u64) {
        if self.pending.get() == CHANGED
            && matches!(action, 3 | 4 | FIND)
            && let Some(edit) = &self.edit
        {
            edit.deferred.set(action);
            return;
        }
        if action == FAILURE
            || ((self.pending.get() == IDLE || action == CANCEL && self.pending.get() != FAILURE)
                && !self.updating.get())
        {
            self.pending.set(action)
        }
    }
    fn poll(&self) -> u64 {
        if !self.valid() || unsafe { IsWindowVisible(self.surface.get()) == 0 } {
            return FAILURE;
        }
        // The modal owner contains no managed controls. Only take its own
        // initial focus, never focus another window or a pending confirmation.
        unsafe {
            if GetActiveWindow() == self.host
                && GetFocus() == self.host
                && IsWindowEnabled(self.host) != 0
            {
                let d = self.current.borrow().clone();
                SetFocus(
                    self.children.get()[if d.visible(QUERY) && !d.busy {
                        QUERY
                    } else {
                        DISMISS
                    }],
                );
            }
        }
        let action = self.pending.get();
        if action == IDLE
            && let Some(edit) = &self.edit
            && !edit.dirty.get()
        {
            return edit.deferred.replace(IDLE);
        }
        if action > CANCEL {
            self.pending.set(IDLE)
        }
        action
    }
}

// No borrowed Rust data is retained across a call to DefSubclassProc. All
// operations are looked up afresh on the window's own UI thread.
unsafe extern "system" fn procedure(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let Some(s) = lookup(data as u64) else {
        return unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
    };
    let i = id - ID;
    let root = s.surface.get();
    let children = s.children.get();
    let d = s.current.borrow().clone();
    let layout = s.layout.get();
    let inside = unsafe { IsWindowVisible(root) != 0 && IsWindowEnabled(s.host) != 0 };
    unsafe {
        match msg {
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(procedure), id);
                if i == N {
                    s.surface.set(null_mut())
                }
                s.event(FAILURE);
            }
            WM_ERASEBKGND if i == N || i == CHOICE => return 1,
            WM_PAINT | WM_PRINTCLIENT if i == N || i == CHOICE => {
                let mut ps = PAINTSTRUCT::default();
                let dc = if msg == WM_PAINT {
                    BeginPaint(hwnd, &mut ps)
                } else {
                    wp as HDC
                };
                let mut r = RECT::default();
                let ok = !dc.is_null()
                    && GetClientRect(hwnd, &mut r) != 0
                    && if i == N {
                        paint::base(
                            dc,
                            &d,
                            layout,
                            GetFocus() == children[if d.add.is_some() { QUERY } else { CHOICE }],
                        )
                    } else {
                        paint::combo(dc, &d, layout, r)
                    };
                if !ok {
                    s.event(FAILURE)
                }
                if msg == WM_PAINT {
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX
                if i == N
                    && d.add.is_some()
                    && (lp as HWND == children[QUERY] || lp as HWND == children[RESULTS]) =>
            {
                let bg = if lp as HWND == children[QUERY] {
                    d.field()
                } else {
                    d.bg()
                };
                let dc = wp as HDC;
                SetTextColor(dc, crate::paint::color(if d.dark { d.ink() } else { 0 }));
                SetBkColor(dc, crate::paint::color(bg));
                SetDCBrushColor(dc, crate::paint::color(bg));
                return GetStockObject(DC_BRUSH) as isize;
            }
            WM_DRAWITEM if i == N && (ID..ID + N).contains(&wp) && lp != 0 => {
                let id = wp - ID;
                let draw = &*(lp as *const DRAWITEMSTRUCT);
                if children[id].is_null() || draw.hwndItem != children[id] || draw.hDC.is_null() {
                    return 0;
                }
                let state = draw.itemState;
                let ok = if id == RESULTS {
                    d.add
                        .as_ref()
                        .and_then(|a| a.rows.get(draw.itemID as usize))
                        .is_none_or(|row| {
                            paint::result(
                                draw.hDC,
                                &d,
                                layout,
                                draw.rcItem,
                                row,
                                state & ODS_SELECTED != 0,
                            )
                        })
                } else if id == CHOICE {
                    if state & ODS_COMBOBOXEDIT != 0 {
                        paint::combo(draw.hDC, &d, layout, draw.rcItem)
                    } else if let Some(item) = d.options.get(draw.itemID as usize) {
                        paint::popup(
                            draw.hDC,
                            item,
                            layout,
                            draw.rcItem,
                            state & ODS_SELECTED != 0,
                            state & ODS_FOCUS != 0,
                        )
                    } else {
                        true
                    }
                } else {
                    paint::control(
                        draw.hDC,
                        &d,
                        layout,
                        id,
                        draw.rcItem,
                        paint::Interaction {
                            hot: s.hot.get() == id,
                            pressed: state & ODS_SELECTED != 0,
                            focus: state & ODS_FOCUS != 0,
                            cues: state & ODS_NOFOCUSRECT == 0,
                        },
                    )
                };
                if !ok {
                    s.event(FAILURE)
                }
                return 1;
            }
            WM_COMMAND if i == N && !s.updating.get() && inside => {
                let key = wp & 0xffff;
                if !(ID..ID + N).contains(&key) {
                    return 0;
                }
                let id = key - ID;
                let control = children[id];
                let notice = (wp >> 16) & 0xffff;
                if control.is_null()
                    || lp as HWND != control
                    || IsWindowEnabled(control) == 0
                    || IsWindowVisible(control) == 0
                {
                    return 0;
                }
                if s.application_command(&d, id, notice) {
                    return 0;
                }
                if id == CHOICE && notice == CBN_SELENDOK as usize {
                    let selected = SendMessageW(control, CB_GETCURSEL, 0, 0);
                    // A UI command such as Browse is never an installable
                    // choice. Keep the prior selection until the host replies.
                    SendMessageW(control, CB_SETCURSEL, d.selected, 0);
                    if let Some(action) = d.event(CHOICE, selected as usize) {
                        s.event(action)
                    }
                    InvalidateRect(control, null(), 0);
                } else if button(id)
                    && notice == BN_CLICKED as usize
                    && let Some(action) = d.event(id, 0)
                {
                    s.event(action)
                }
                return 0;
            }
            WM_GETDLGCODE if i != N => {
                return DefSubclassProc(hwnd, msg, wp, lp)
                    | (DLGC_WANTTAB | DLGC_WANTALLKEYS) as isize;
            }
            WM_KEYDOWN if i != N && inside => {
                let dropped = i == CHOICE && SendMessageW(hwnd, CB_GETDROPPEDSTATE, 0, 0) != 0;
                match wp as u16 {
                    VK_ESCAPE if !dropped => {
                        if let Some(action) = d.event(CLOSE, 0) {
                            s.event(action)
                        }
                        return 0;
                    }
                    VK_RETURN if i == QUERY && !d.busy => {
                        if lp & (1 << 30) == 0 {
                            s.event(FIND)
                        }
                        return 0;
                    }
                    VK_DOWN
                        if i == QUERY && SendMessageW(children[RESULTS], LB_GETCOUNT, 0, 0) > 0 =>
                    {
                        SetFocus(children[RESULTS]);
                        return 0;
                    }
                    VK_RETURN if button(i) => {
                        if lp & (1 << 30) == 0
                            && let Some(action) = d.event(i, 0)
                        {
                            s.event(action)
                        }
                        return 0;
                    }
                    VK_TAB => {
                        if dropped {
                            SendMessageW(hwnd, CB_SHOWDROPDOWN, 0, 0);
                        }
                        let next = GetNextDlgTabItem(
                            root,
                            hwnd,
                            (GetKeyState(VK_SHIFT as i32) < 0) as i32,
                        );
                        if !next.is_null() {
                            SetFocus(next);
                        }
                        return 0;
                    }
                    _ => {}
                }
            }
            WM_CHAR
                if wp == VK_TAB as usize
                    || (button(i) || i == QUERY)
                        && (wp == VK_ESCAPE as usize || wp == VK_RETURN as usize) =>
            {
                return 0;
            }
            WM_MOUSEMOVE if button(i) && s.hot.get() != i => {
                s.hot.set(i);
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
                InvalidateRect(hwnd, null(), 0);
            }
            WM_MOUSELEAVE if button(i) && s.hot.get() == i => {
                s.hot.set(N);
                InvalidateRect(hwnd, null(), 0);
            }
            WM_SETCURSOR if button(i) && d.enabled(i) => {
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                return 1;
            }
            WM_SETFOCUS | WM_KILLFOCUS if matches!(i, CHOICE | QUERY) => {
                InvalidateRect(root, null(), 0);
                InvalidateRect(hwnd, null(), 0);
            }
            WM_SETFOCUS if i == N => {
                SetFocus(children[DISMISS]);
                return 0;
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

fn guard<T: Default>(f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_default()
}
unsafe fn read(bytes: *const u8, size: u32) -> Option<Rc<Display>> {
    if bytes.is_null() || size == 0 || size as usize > MAX_SIZE {
        return None;
    }
    // The pinned host owns this input array for the duration of this call.
    Display::parse(unsafe { std::slice::from_raw_parts(bytes, size as usize) }).map(Rc::new)
}

/// Returns an opaque, UI-thread-local handle, or zero on failure.
/// # Safety
/// The caller supplies size valid bytes for the duration of this call.
#[cfg(test)]
pub unsafe extern "system" fn rd_maintenance_open(
    host: HWND,
    owner: HWND,
    bytes: *const u8,
    size: u32,
) -> u64 {
    guard(|| {
        unsafe { read(bytes, size) }
            .and_then(|d| Dialog::open(host, owner, d))
            .unwrap_or_default()
    })
}
/// # Safety
/// The caller supplies size valid bytes for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_update(
    token: u64,
    bytes: *const u8,
    size: u32,
) -> u32 {
    guard(|| {
        let Some(view) = lookup(token) else { return 0 };
        if !view.updating.get()
            && unsafe { read(bytes, size) }.is_some_and(|d| view.present(d, false))
        {
            return 1;
        }
        view.event(FAILURE);
        0
    })
}
/// Low DWORD: 0 failed, 1 idle, 2 cancel, 3/4 tab, 5 selection, 6 primary,
/// 7 find, 8 query changed, 9 back, 10 double click. For 5 and 10 only, the
/// high DWORD contains the displayed zero-based index.
#[unsafe(no_mangle)]
pub extern "system" fn rd_maintenance_poll(token: u64) -> u64 {
    guard(|| lookup(token).map_or(FAILURE, |view| view.poll()))
}
#[cfg(test)]
pub extern "system" fn rd_maintenance_close(token: u64) -> u32 {
    guard(|| remove(token) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn sample() -> serde_json::Value {
        serde_json::json!({"Title":"Maintenance","Target":"Fixture","First":"Software","Second":"Remote Debugger",
            "Close":"Close","Heading":"Account","Identity":"Example","Caption":"Application",
            "VersionLabel":"Version","Version":"1.0","Hint":"Example hint","Action":"Install","Status":"Ready","Detail":"Ready",
            "Options":["Demo","Search…","Browse…"],"Selected":0,"Debugger":false,"Busy":false,"CanChoose":true,
            "CanSubmit":true,"Failed":false,"Done":false,"Dark":false,"HighContrast":false})
    }
    fn parse(value: &serde_json::Value) -> Option<Display> {
        Display::parse(&serde_json::to_vec(value).unwrap())
    }
    #[test]
    fn disabled_stale_and_invalid_choices_never_issue_primary() {
        let mut sample = sample();
        let d = parse(&sample).unwrap();
        assert_eq!(d.event(CHOICE, 2), Some((2 << 32) | PICK));
        assert_eq!(d.event(CHOICE, 3), None);
        sample["Busy"] = true.into();
        assert!(parse(&sample).is_none());
        sample["CanChoose"] = false.into();
        sample["CanSubmit"] = false.into();
        let busy = parse(&sample).unwrap();
        for i in [CHOICE, FIRST, SECOND, PRIMARY] {
            assert_eq!(busy.event(i, 0), None)
        }
        for i in [CLOSE, DISMISS] {
            assert_eq!(busy.event(i, 0), Some(CANCEL))
        }
        sample["Selected"] = 3.into();
        assert!(parse(&sample).is_none());
        sample["Selected"] = 0.into();
        sample["Close"] = "Close\0other".into();
        assert!(parse(&sample).is_none());
    }
    #[test]
    fn hidden_add_page_uses_real_bounded_edit_list_and_review_controls() {
        use windows_sys::Win32::UI::Controls::EM_GETLIMITTEXT;
        let mut sample = sample();
        sample["Options"] = serde_json::json!([]);
        sample["Add"] = serde_json::json!({"Placeholder":"Type a name", "Secondary":"Cancel", "Rows":[
            {"Name":"Demo", "Id":"Sample.Demo", "Version":"1.0"},{"Name":"Other","Id":"Sample.Other","Version":"2"}
        ],"Index":0,"Review":null});
        unsafe {
            let parent = || {
                CreateWindowExW(
                    0,
                    w!("STATIC"),
                    null(),
                    WS_POPUP,
                    0,
                    0,
                    800,
                    600,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            let owner = parent();
            let host = parent();
            let bytes = serde_json::to_vec(&sample).unwrap();
            let token = rd_maintenance_open(host, owner, bytes.as_ptr(), bytes.len() as u32);
            assert_ne!(token, 0);
            let state = lookup(token).unwrap();
            let children = state.children.get();
            let root = state.surface.get();
            let query = children[QUERY];
            let results = children[RESULTS];
            assert_eq!(IsWindowVisible(host), 0);
            assert_eq!(GetNextDlgTabItem(root, children[SECOND], 0), query);
            assert_eq!(GetNextDlgTabItem(root, query, 0), children[SEARCH]);
            assert_eq!(GetNextDlgTabItem(root, children[SEARCH], 0), results);
            assert_eq!(SendMessageW(query, EM_GETLIMITTEXT, 0, 0), 100);
            assert_eq!(SendMessageW(results, LB_GETCOUNT, 0, 0), 2);
            assert_eq!(SendMessageW(results, LB_GETCURSEL, 0, 0), 0);
            assert_eq!(
                SendMessageW(results, LB_GETITEMHEIGHT, 0, 0),
                state.layout.get().row_height() as isize
            );
            let mut query_buf = [0u16; 101];
            assert_eq!(rd_maintenance_query(token, query_buf.as_mut_ptr(), 101), 0);
            let d = state.current.borrow().clone();
            assert!(state.application_command(&d, QUERY, EN_CHANGE as usize));
            assert_eq!(state.pending.get(), CHANGED);
            assert_eq!(SendMessageW(results, LB_GETCOUNT, 0, 0), 0);
            assert_eq!(IsWindowEnabled(children[PRIMARY]), 0);
            assert!(state.present(d, false));
            assert_eq!(SendMessageW(results, LB_GETCOUNT, 0, 0), 0);
            assert_eq!(state.pending.replace(IDLE), CHANGED);
            sample["Add"]["Review"] = serde_json::json!({"Title":"Example","Labels":["Version","Publisher","Source","Installer"],
                "Values":["1.0","Example","File","Example"],"Verified":"Signature","TitleTip":"Title","PublisherTip":"Company","SourceTip":"File"});
            sample["Add"]["Secondary"] = "Back".into();
            let bytes = serde_json::to_vec(&sample).unwrap();
            assert_eq!(
                rd_maintenance_update(token, bytes.as_ptr(), bytes.len() as u32),
                1
            );
            let d = state.current.borrow().clone();
            assert_eq!(d.event(CLOSE, 0), Some(BACK));
            assert_eq!(d.event(SECOND, 0), None);
            assert_eq!(d.event(SEARCH, 0), None);
            assert_eq!(
                GetNextDlgTabItem(root, children[DISMISS], 0),
                children[CLOSE]
            );
            assert_eq!(GetWindowLongW(query, GWL_STYLE) as u32 & WS_VISIBLE, 0);
            assert_eq!(
                GetWindowLongW(children[VERIFIED], GWL_STYLE) as u32 & WS_VISIBLE,
                WS_VISIBLE
            );
            assert_eq!(rd_maintenance_close(token), 1);
            DestroyWindow(host);
            DestroyWindow(owner);
        }
    }

    #[test]
    fn hidden_control_tree_has_named_buttons_tab_order_and_no_live_actions() {
        unsafe {
            let parent = || {
                CreateWindowExW(
                    0,
                    w!("STATIC"),
                    null(),
                    WS_POPUP,
                    0,
                    0,
                    800,
                    600,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            let owner = parent();
            let host = parent();
            let mut payload = sample();
            let bytes = serde_json::to_vec(&payload).unwrap();
            let token = rd_maintenance_open(host, owner, bytes.as_ptr(), bytes.len() as u32);
            assert_ne!(token, 0);
            let state = lookup(token).unwrap();
            let children = state.children.get();
            let root = state.surface.get();
            assert_eq!(IsWindowVisible(host), 0);
            assert_eq!(IsWindowVisible(root), 0);
            assert_eq!(rd_maintenance_poll(token), FAILURE);
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            SendMessageW(root, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
            for (i, &h) in children[..BASIC].iter().enumerate() {
                let mut name = [0u16; 128];
                let len = GetWindowTextW(h, name.as_mut_ptr(), 128) as usize;
                assert_eq!(
                    String::from_utf16_lossy(&name[..len]),
                    state.current.borrow().caption(i),
                    "control {i}"
                );
                assert_eq!(
                    GetWindowLongW(h, GWL_STYLE) as u32 & WS_TABSTOP != 0,
                    button(i) || i == CHOICE
                );
                let mut r = RECT::default();
                GetClientRect(h, &mut r);
                let b = state.layout.get().controls[i];
                assert_eq!((r.right, r.bottom), (b.2, b.3), "control {i}");
                SendMessageW(h, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                assert_eq!(state.pending.get(), IDLE, "control {i}");
            }
            DeleteDC(dc);
            assert_eq!(
                GetNextDlgTabItem(root, children[SECOND], 0),
                children[CHOICE]
            );
            assert_eq!(
                GetNextDlgTabItem(root, children[DISMISS], 1),
                children[PRIMARY]
            );
            assert_eq!(SendMessageW(children[CHOICE], CB_GETCOUNT, 0, 0), 3);
            // The synthetic, hidden parent must never accept activation.
            SendMessageW(root, WM_COMMAND, ID + PRIMARY, children[PRIMARY] as isize);
            assert_eq!(state.pending.get(), IDLE);
            state.event(6);
            payload["CanSubmit"] = false.into();
            let disabled = serde_json::to_vec(&payload).unwrap();
            assert_eq!(
                rd_maintenance_update(token, disabled.as_ptr(), disabled.len() as u32),
                1
            );
            assert_eq!(state.pending.get(), IDLE);
            assert_eq!(IsWindowEnabled(children[PRIMARY]), 0);
            state.event(CANCEL);
            state.event(6);
            assert_eq!(state.pending.get(), CANCEL);
            assert_eq!(rd_maintenance_update(token, null(), 0), 0);
            assert_eq!(state.pending.get(), FAILURE);
            let tips = state.tips.get();
            assert_eq!(rd_maintenance_close(token), 1);
            assert_eq!(IsWindow(tips), 0);
            assert_eq!(IsWindow(root), 0);
            assert_eq!(rd_maintenance_close(token), 0);
            DestroyWindow(host);
            DestroyWindow(owner);
        }
    }
}
