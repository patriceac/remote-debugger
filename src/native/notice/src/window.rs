use crate::{
    Mode, Pending, Status, Style,
    paint::{self, Bounds, CLOSE, COUNT, END, Interaction, VIEW},
};
use std::{
    cell::{Cell, RefCell},
    io,
    ptr::{null, null_mut},
    rc::{Rc, Weak},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::*,
        },
        System::LibraryLoader::*,
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, WM_MOUSELEAVE},
            HiDpi::GetDpiForWindow,
            Input::{
                GetCurrentInputMessageSource, IMDT_KEYBOARD, IMDT_MOUSE, IMDT_PEN, IMDT_TOUCH,
                IMDT_TOUCHPAD, IMO_HARDWARE, INPUT_MESSAGE_SOURCE, KeyboardAndMouse::*,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const ID: usize = 100;
const TIMER: usize = 1;
const SS_OWNERDRAW: u32 = 0x0d;
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// This object and its message loop belong to one UI thread. The signed
/// host must preserve its own fallback and retain the DLL until close.
pub struct Notice {
    state: Rc<State>,
    class: Vec<u16>,
    module: HMODULE,
}

// Obtain a strong local reference for the duration of a message, including
// reentrant destruction, without relying on pointer-valued window userdata.
thread_local! {
    static WINDOWS:RefCell<Vec<(HWND,Weak<State>)>> = const {RefCell::new(Vec::new())};
}
fn lookup(hwnd: HWND) -> Option<Rc<State>> {
    WINDOWS
        .try_with(|v| {
            v.try_borrow()
                .ok()?
                .iter()
                .find(|p| p.0 == hwnd)?
                .1
                .upgrade()
        })
        .ok()
        .flatten()
}

struct State {
    style: Style,
    hwnd: Cell<HWND>,
    dpi: Cell<u32>,
    controls: Cell<[HWND; COUNT]>,
    started: Cell<Option<Instant>>,
    pending: Cell<Pending>,
    terminal: Cell<Option<Status>>,
    painted: Cell<u32>,
    hot: Cell<Option<usize>>,
    observed: Cell<bool>,
    pressed: Cell<Option<(usize, u32)>>,
}
impl State {
    fn wanted(&self, index: usize) -> bool {
        index != VIEW || self.style.mode != Mode::Details
    }
    fn fail(&self) {
        self.terminal.set(Some(Status::Failed));
    }
    fn finish(&self, reason: Status) {
        if self.terminal.get().is_some()
            || self.style.mode != Mode::Invitation && self.pending.get().action.is_some()
        {
            return;
        }
        self.pending.take();
        self.terminal.set(Some(reason));
        if !self.destroy() {
            self.fail();
        }
    }
    fn destroy(&self) -> bool {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return true;
        }
        // SAFETY: only this thread owns the window. WM_NCDESTROY clears hwnd.
        unsafe {
            KillTimer(hwnd, TIMER);
            DestroyWindow(hwnd) != 0 && self.hwnd.get().is_null()
        }
    }
    fn click(&self, index: usize) {
        if self.style.mode == Mode::Invitation
            || self.terminal.get().is_some()
            || self.started.get().is_none()
        {
            return;
        }
        let mut pending = self.pending.get();
        match index {
            CLOSE => self.finish(Status::Dismissed),
            VIEW if self.wanted(VIEW) => pending.request(Status::ViewSession),
            END => pending.request(Status::EndSupport),
            _ => return,
        }
        self.pending.set(pending);
    }
    fn invitation_status(&self) -> Status {
        if let Some(reason) = self.terminal.get() {
            return reason;
        }
        if !self.visible() || self.started.get().is_none() {
            self.fail();
            return Status::Failed;
        }
        if self
            .started
            .get()
            .is_some_and(|start| start.elapsed() >= crate::LIFETIME)
        {
            self.finish(Status::Expired);
            return Status::Expired;
        }
        Status::Visible
    }

    fn poll_invitation(&self) -> Status {
        let status = self.invitation_status();
        if status != Status::Visible {
            return status;
        }
        if !self.observed.replace(true) {
            return Status::Visible;
        }
        match self.pending.take().action {
            Some(action @ (Status::AllowClicked | Status::DeclineClicked)) => {
                self.terminal.set(Some(Status::Dismissed));
                action
            }
            None => Status::Visible,
            _ => Status::Failed,
        }
    }

    // An ordinary BN_CLICKED notification, BM_CLICK or synthetic key is
    // insufficient. Require matching local press and release on a visible
    // button. The caller still owns the desktop/session authorization checks.
    fn invitation_input(&self, index: usize, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
        let (trigger, down) = match msg {
            WM_CANCELMODE | WM_CAPTURECHANGED | WM_KILLFOCUS => {
                if self
                    .pressed
                    .get()
                    .is_some_and(|(button, _)| button == index)
                {
                    self.pressed.set(None);
                }
                return;
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP => (WM_LBUTTONDOWN, msg == WM_LBUTTONDOWN),
            WM_KEYDOWN | WM_KEYUP if matches!(wp as u16, VK_SPACE | VK_RETURN) => {
                if msg == WM_KEYDOWN && lp & (1 << 30) != 0 {
                    return;
                }
                (wp as u32, msg == WM_KEYDOWN)
            }
            _ => return,
        };
        let gesture = (index, trigger);
        let previous = self.pressed.take();
        if !self.observed.get() || !down && previous != Some(gesture) {
            return;
        }
        // SAFETY: this is the current child message on the owning UI thread.
        unsafe {
            let mut source = INPUT_MESSAGE_SOURCE::default();
            if GetCurrentInputMessageSource(&mut source) == 0 || source.originId != IMO_HARDWARE {
                return;
            }
            if trigger == WM_LBUTTONDOWN {
                let mut point = POINT {
                    x: lp as i16 as i32,
                    y: (lp >> 16) as i16 as i32,
                };
                if !matches!(
                    source.deviceType,
                    IMDT_MOUSE | IMDT_PEN | IMDT_TOUCH | IMDT_TOUCHPAD
                ) || ClientToScreen(hwnd, &mut point) == 0
                    || WindowFromPoint(point) != hwnd
                    || !down && GetCapture() != hwnd
                {
                    return;
                }
            } else if source.deviceType != IMDT_KEYBOARD || GetFocus() != hwnd {
                return;
            }
            if GetForegroundWindow() != self.hwnd.get() {
                return;
            }
        }
        if !self.visible()
            || self
                .started
                .get()
                .is_none_or(|t| t.elapsed() >= crate::LIFETIME)
        {
            self.fail();
            return;
        }
        if down {
            self.pressed.set(Some(gesture));
            return;
        }
        let mut pending = self.pending.get();
        match index {
            VIEW if pending.action.is_none() => pending.request(Status::AllowClicked),
            END => pending.request(Status::DeclineClicked),
            CLOSE => {
                self.pending.take();
                self.terminal.set(Some(Status::Dismissed));
                return;
            }
            _ => return,
        }
        self.pending.set(pending);
    }

    fn tick(&self) {
        let Some(start) = self.started.get() else {
            return;
        };
        if self.pending.get().expired(self.style.mode, start.elapsed()) {
            self.finish(Status::Expired);
        } else if self.style.mode != Mode::Details {
            let rect = paint::progress(self.dpi.get(), std::time::Duration::ZERO).rect();
            // SAFETY: invalidation is limited to this window's countdown strip.
            unsafe {
                if InvalidateRect(self.hwnd.get(), &rect, 0) == 0 {
                    self.fail();
                }
            }
        }
    }
    fn mask(&self) -> u32 {
        let all = (1 << (COUNT + 1)) - 1;
        if self.wanted(VIEW) {
            all
        } else {
            all & !(1 << VIEW)
        }
    }
    fn mark(&self, index: usize, ok: bool) {
        if ok {
            self.painted.set(self.painted.get() | (1 << index));
        } else {
            self.fail();
        }
    }
    fn place(&self, show: bool) -> bool {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return false;
        }
        // SAFETY: all handles are owned by this UI thread. Positioning never
        // activates the notice or moves focus away from the person's work.
        unsafe {
            let dpi = GetDpiForWindow(hwnd);
            if !(48..=960).contains(&dpi) {
                return false;
            }
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let primary = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            if primary.is_null() || GetMonitorInfoW(primary, &mut monitor) == 0 {
                return false;
            }
            let area = monitor.rcWork;
            let Bounds(_, _, w, h) = paint::dimensions(dpi);
            if area.right - area.left < w || area.bottom - area.top < h {
                return false;
            }
            self.dpi.set(dpi);
            self.painted.set(0);
            for (i, child) in self.controls.get().into_iter().enumerate() {
                if !self.wanted(i) {
                    continue;
                }
                let Bounds(x, y, cw, ch) = paint::bounds(i, dpi);
                if child.is_null()
                    || SetWindowPos(
                        child,
                        null_mut(),
                        x,
                        y,
                        cw,
                        ch,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    ) == 0
                {
                    return false;
                }
            }
            let flags = SWP_NOACTIVATE | if show { SWP_SHOWWINDOW } else { 0 };
            if SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                (area.right - w - 24).max(area.left),
                (area.bottom - h - 24).max(area.top),
                w,
                h,
                flags,
            ) == 0
            {
                return false;
            }
            !show
                || RedrawWindow(
                    hwnd,
                    null(),
                    null_mut(),
                    RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN,
                ) != 0
        }
    }
    fn visible(&self) -> bool {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() || self.painted.get() != self.mask() || self.terminal.get().is_some() {
            return false;
        }
        // SAFETY: the checks are against our own known window and its exact
        // native controls. A destroyed, hidden or disabled End button fails.
        unsafe {
            let mut cloaked = 0u32;
            if IsWindowVisible(hwnd) == 0
                || IsIconic(hwnd) != 0
                || IsWindowEnabled(hwnd) == 0
                || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST == 0
                || DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED as u32,
                    (&mut cloaked as *mut u32).cast(),
                    size_of::<u32>() as u32,
                ) < 0
                || cloaked != 0
            {
                return false;
            }
            let mut client = RECT::default();
            let dpi = self.dpi.get();
            let Bounds(_, _, w, h) = paint::dimensions(dpi);
            if GetClientRect(hwnd, &mut client) == 0 || client.right != w || client.bottom != h {
                return false;
            }
            for (i, child) in self.controls.get().into_iter().enumerate() {
                if !self.wanted(i) {
                    continue;
                }
                let Bounds(x, y, w, h) = paint::bounds(i, dpi);
                let mut actual = RECT::default();
                let mut origin = POINT { x, y };
                if child.is_null()
                    || GetDlgItem(hwnd, (ID + i) as i32) != child
                    || IsWindowEnabled(child) == 0
                    || IsWindowVisible(child) == 0
                    || GetWindowRect(child, &mut actual) == 0
                    || ClientToScreen(hwnd, &mut origin) == 0
                    || actual.left != origin.x
                    || actual.top != origin.y
                    || actual.right - actual.left != w
                    || actual.bottom - actual.top != h
                {
                    return false;
                }
                if self.style.mode == Mode::Invitation {
                    // A topmost window can still be covered or moved offscreen.
                    let center = POINT {
                        x: origin.x + w / 2,
                        y: origin.y + h / 2,
                    };
                    if GetAncestor(WindowFromPoint(center), GA_ROOT) != hwnd {
                        return false;
                    }
                }
            }
            true
        }
    }
}

impl Notice {
    fn create(style: Style) -> io::Result<Self> {
        let state = Rc::new(State {
            style,
            hwnd: Cell::default(),
            dpi: Cell::new(96),
            controls: Cell::new([null_mut(); COUNT]),
            started: Cell::default(),
            pending: Cell::default(),
            terminal: Cell::default(),
            painted: Cell::new(0),
            hot: Cell::default(),
            observed: Cell::new(false),
            pressed: Cell::default(),
        });
        let class = paint::wide(&format!(
            "RemoteDebugger.Notice.{}",
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        // SAFETY: registration belongs to the module implementing this window
        // procedure. The class and all child controls are destroyed before
        // the host may unload it. Creation starts completely hidden.
        unsafe {
            let mut module = null_mut();
            if GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                procedure as *const () as *const u16,
                &mut module,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let definition = WNDCLASSW {
                hInstance: module,
                lpfnWndProc: Some(procedure),
                lpszClassName: class.as_ptr(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..Default::default()
            };
            if RegisterClassW(&definition) == 0 {
                return Err(io::Error::last_os_error());
            }
            let notice = Self {
                state,
                class,
                module,
            };
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                notice.class.as_ptr(),
                w!("Remote Debugger"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                440,
                222,
                null_mut(),
                null_mut(),
                module,
                null(),
            );
            if hwnd.is_null() {
                return Err(io::Error::last_os_error());
            }
            let state = &notice.state;
            state.hwnd.set(hwnd);
            WINDOWS.with(|windows| windows.borrow_mut().push((hwnd, Rc::downgrade(state))));
            let mut controls = [null_mut(); COUNT];
            for (i, slot) in controls.iter_mut().enumerate() {
                if !state.wanted(i) {
                    continue;
                }
                let label = paint::wide(paint::name(i, style));
                let (class, flags) = if i >= CLOSE {
                    (w!("BUTTON"), BS_OWNERDRAW as u32 | WS_TABSTOP)
                } else {
                    (w!("STATIC"), SS_OWNERDRAW)
                };
                *slot = CreateWindowExW(
                    0,
                    class,
                    label.as_ptr(),
                    WS_CHILD | WS_VISIBLE | flags,
                    0,
                    0,
                    0,
                    0,
                    hwnd,
                    (ID + i) as HMENU,
                    module,
                    null(),
                );
                if slot.is_null()
                    || (i >= CLOSE && SetWindowSubclass(*slot, Some(button), ID + i, i) == 0)
                {
                    return Err(io::Error::last_os_error());
                }
            }
            state.controls.set(controls);
            if !state.place(false) {
                return Err(io::Error::other("Notice layout unavailable"));
            }
            Ok(notice)
        }
    }
    /// Call on the host's UI thread with its message pump running. An error
    /// means the host must retain or immediately show its existing notice.
    pub fn show(style: Style) -> io::Result<Self> {
        let notice = Self::create(style)?;
        let state = &notice.state;
        state.started.set(Some(Instant::now()));
        if !state.place(true) || !state.visible() {
            return Err(io::Error::other("Notice not visible"));
        }
        // SAFETY: standard timer delivered on this UI thread. No callback pointer.
        if style.mode != Mode::Details
            && unsafe { SetTimer(state.hwnd.get(), TIMER, 33, None) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(notice)
    }
    /// Return one pending action without hiding any controls. The caller must
    /// process the request for this exact notice and dispose of the handle.
    pub fn poll(&self) -> Status {
        let state = &self.state;
        if self.invitation() {
            return state.poll_invitation();
        }
        if let Some(action) = state.pending.take().action {
            return action;
        }
        if let Some(reason) = state.terminal.get() {
            return reason;
        }
        if !state.visible() {
            state.fail();
            return Status::Failed;
        }
        Status::Visible
    }
    pub(crate) fn invitation(&self) -> bool {
        self.state.style.mode == Mode::Invitation
    }
    pub fn close(&self) -> bool {
        self.state.destroy()
    }

    /// Only for a local user's explicit tray command on existing details.
    /// The initial notification never activates itself or requests focus.
    pub fn activate(&self) -> bool {
        let state = &self.state;
        if state.style.mode != Mode::Details || !state.visible() {
            return false;
        }
        let hwnd = state.hwnd.get();
        // SAFETY: this is the same verified, visible notice on the owning
        // thread. Windows retains its normal foreground restrictions.
        unsafe { SetForegroundWindow(hwnd) != 0 && GetForegroundWindow() == hwnd }
    }
}
impl Drop for Notice {
    fn drop(&mut self) {
        if self.close() {
            // SAFETY: unique registration, all windows of that class are gone.
            unsafe {
                UnregisterClassW(self.class.as_ptr(), self.module);
            }
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: this procedure is registered only for our private window class.
    // Identifiers and control handles are paired before using a notification.
    unsafe {
        let Some(state) = lookup(hwnd) else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let elapsed = state.started.get().map(|t| t.elapsed()).unwrap_or_default();
                let ok =
                    !dc.is_null() && paint::background(dc, state.style, state.dpi.get(), elapsed);
                EndPaint(hwnd, &ps);
                state.mark(COUNT, ok);
                0
            }
            WM_ERASEBKGND => 1,
            WM_DRAWITEM if (ID..ID + COUNT).contains(&wp) && lp != 0 => {
                let i = wp - ID;
                let child = state.controls.get()[i];
                // WM_DRAWITEM supplies a DRAWITEMSTRUCT valid for this callback.
                let request = &*(lp as *const DRAWITEMSTRUCT);
                if child.is_null()
                    || request.hwndItem != child
                    || request.CtlID as usize != wp
                    || request.hDC.is_null()
                {
                    return 0;
                }
                let flags = request.itemState;
                let interaction = Interaction {
                    hot: state.hot.get() == Some(i),
                    down: flags & ODS_SELECTED != 0,
                    focus: i >= CLOSE && flags & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS,
                };
                let ok = paint::control(
                    request.hDC,
                    i,
                    state.style,
                    state.dpi.get(),
                    request.rcItem,
                    interaction,
                );
                state.mark(i, ok);
                1
            }
            WM_COMMAND if (ID + CLOSE..ID + COUNT).contains(&wp) && lp != 0 => {
                let i = wp - ID; // BN_CLICKED == 0 in the high word
                if state.controls.get()[i] == lp as HWND
                    && GetDlgItem(hwnd, wp as i32) == lp as HWND
                {
                    state.click(i);
                }
                0
            }
            WM_TIMER if wp == TIMER => {
                state.tick();
                0
            }
            WM_CLOSE => {
                state.finish(Status::Dismissed);
                0
            }
            WM_SHOWWINDOW
                if wp == 0
                    && state.style.mode == Mode::Invitation
                    && state.observed.get()
                    && state.terminal.get().is_none() =>
            {
                state.fail();
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                state.pressed.set(None);
                if !state.place(IsWindowVisible(hwnd) != 0 && state.started.get().is_some()) {
                    state.fail();
                }
                0
            }
            WM_NCDESTROY => {
                state.hwnd.set(null_mut());
                if state.terminal.get().is_none() {
                    state.fail();
                }
                let _ = WINDOWS.try_with(|windows| windows.borrow_mut().retain(|v| v.0 != hwnd));
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe extern "system" fn button(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    index: usize,
) -> LRESULT {
    // SAFETY: leave ordinary press, release, Space and accessibility semantics
    // with the standard BUTTON control. Route Tab only within this notice.
    unsafe {
        let parent = GetParent(hwnd);
        if let Some(state) = lookup(parent)
            && state.style.mode == Mode::Invitation
        {
            if msg == WM_KEYDOWN && wp == VK_ESCAPE as usize {
                state.finish(Status::Dismissed);
                return 0;
            }
            state.invitation_input(index, hwnd, msg, wp, lp);
        }
        match msg {
            WM_SETCURSOR => {
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                return 1;
            }
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                if let Some(state) = lookup(parent) {
                    let hot = if msg == WM_MOUSEMOVE {
                        Some(index)
                    } else {
                        None
                    };
                    if state.hot.get() != hot && (hot.is_some() || state.hot.get() == Some(index)) {
                        if hot.is_some() {
                            let mut tracking = TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: hwnd,
                                dwHoverTime: 0,
                            };
                            TrackMouseEvent(&mut tracking);
                        }
                        state.hot.set(hot);
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            WM_KEYDOWN if wp == VK_TAB as usize && GetFocus() == hwnd => {
                let next =
                    GetNextDlgTabItem(parent, hwnd, (GetKeyState(VK_SHIFT as i32) < 0) as i32);
                if !next.is_null() {
                    SetFocus(next);
                }
                return 0;
            }
            WM_KEYDOWN if wp == VK_RETURN as usize && GetFocus() == hwnd => {
                if lp & (1 << 30) == 0
                    && let Some(state) = lookup(parent)
                {
                    state.click(index);
                }
                return 0;
            }
            WM_CHAR if wp == VK_TAB as usize || wp == VK_RETURN as usize => return 0,
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(button), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LIFETIME, Language};
    use std::time::Duration;

    #[test]
    fn invitation_never_reuses_notice_actions_or_extends_its_deadline() {
        for action in [
            None,
            Some(Status::AllowClicked),
            Some(Status::DeclineClicked),
        ] {
            let pending = Pending { action };
            assert!(!pending.expired(Mode::Invitation, LIFETIME - Duration::from_millis(1)));
            assert!(pending.expired(Mode::Invitation, LIFETIME));
        }
        for (language, allow, decline) in [
            (Language::English, "Allow", "Decline"),
            (Language::French, "Autoriser", "Refuser"),
            (Language::Spanish, "Permitir", "Rechazar"),
        ] {
            let style = Style {
                language,
                dark: false,
                mode: Mode::Invitation,
            };
            assert_eq!(paint::name(VIEW, style), allow);
            assert_eq!(paint::name(END, style), decline);
        }
    }

    #[test]
    fn countdown_waits_for_pending_end_and_details_stay_open() {
        let mut pending = Pending::default();
        assert_eq!(paint::progress(96, Duration::ZERO), Bounds(4, 218, 436, 4));
        assert_eq!(
            paint::progress(120, Duration::from_secs(5)),
            Bounds(5, 272, 272, 5)
        );
        assert_eq!(paint::progress(144, LIFETIME).2, 0);
        assert!(!pending.expired(Mode::Connected, LIFETIME - Duration::from_millis(1)));
        assert!(pending.expired(Mode::Connected, LIFETIME));
        assert!(!pending.expired(Mode::Details, LIFETIME * 10));
        pending.request(Status::ViewSession);
        pending.request(Status::EndSupport);
        pending.request(Status::ViewSession);
        assert!(!pending.expired(Mode::Connected, LIFETIME * 2));
        assert_eq!(pending.action, Some(Status::EndSupport));
    }

    #[test]
    fn invisible_fixture_has_real_localized_buttons_but_never_reports_visible() {
        // No ShowWindow, SWP_SHOWWINDOW, timer, foreground focus or live host.
        // WM_PRINTCLIENT only renders the isolated control to a memory DC.
        for mode in [Mode::Connected, Mode::Details, Mode::Invitation] {
            let style = Style {
                mode,
                language: Language::French,
                dark: true,
            };
            let notice = Notice::create(style).unwrap();
            let s = &notice.state;
            let parent = s.hwnd.get();
            unsafe {
                assert_eq!(IsWindowVisible(parent), 0);
                let dc = CreateCompatibleDC(null_mut());
                assert!(!dc.is_null());
                let children = s.controls.get();
                for (i, child) in children.into_iter().enumerate() {
                    if mode == Mode::Details && i == VIEW {
                        assert!(child.is_null());
                        continue;
                    }
                    assert_eq!(GetDlgItem(parent, (ID + i) as i32), child);
                    assert_ne!(IsWindowEnabled(child), 0);
                    let mut text = [0u16; 256];
                    let n = GetWindowTextW(child, text.as_mut_ptr(), text.len() as i32) as usize;
                    assert_eq!(
                        String::from_utf16(&text[..n]).unwrap(),
                        paint::name(i, style)
                    );
                    SendMessageW(child, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                }
                DeleteDC(dc);
                assert_eq!(s.painted.get(), s.mask() & !(1 << COUNT));
                assert_eq!(IsWindowVisible(parent), 0);
                assert!(!notice.activate());
                assert_eq!(notice.poll(), Status::Failed);
                assert!(notice.close());
                assert_eq!(IsWindow(parent), 0);
            }
        }
    }
}
