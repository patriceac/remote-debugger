//! Authorized shared-pointer events and local hook callbacks run on one
//! desktop thread. Window messages only wake it, never supply input data.
use super::{
    APPLY, CLICK, DOWN, FOCUS, HOLD, MOVE, RELEASE, RESTORE, SEND, TAG, UP, gesture, send_pointer,
};
use std::{
    cell::Cell,
    ptr::null_mut,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, POINT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::GetAsyncKeyState, WindowsAndMessaging::*},
};

mod overlay;
const POLL: i32 = 5;
const LEAVE: i32 = 6;
const END: i32 = 7;
const WAKE: u32 = WM_APP + 1;
const BUTTONS: [(i32, i32); 3] = [(1, 1), (2, 2), (3, 4)];
static DRAGGING: AtomicBool = AtomicBool::new(false);

#[repr(C)]
#[derive(Default)]
pub struct Reply {
    x: i32,
    y: i32,
    activity: i64,
    click: i64,
    applied: i32,
}

struct Request {
    kind: i32,
    button: i32,
    delta: i32,
    point: [i32; 2],
    label: Option<String>,
    response: mpsc::Sender<Result<Reply, i32>>,
}

type Pending = Arc<Mutex<Option<Request>>>;
struct Worker {
    id: u32,
    pending: Pending,
}
static WORKER: OnceLock<Option<Worker>> = OnceLock::new();

impl Worker {
    fn start() -> Option<Self> {
        let pending: Pending = Arc::default();
        let requests = pending.clone();
        let (ready, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("Shared mouse".into())
            .spawn(move || {
                // Create the thread message queue before publishing its id.
                let mut msg = MSG::default();
                unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
                let Ok(mut state) = State::new() else { return };
                if ready.send(unsafe { GetCurrentThreadId() }).is_err() {
                    return;
                }
                while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
                    if msg.hwnd.is_null() && msg.message == WAKE {
                        let request = requests.lock().unwrap().take();
                        if let Some(req) = request {
                            let result = state.handle(&req);
                            let _ = req.response.send(result);
                        }
                    } else if msg.hwnd.is_null()
                        && msg.message == WM_TIMER
                        && msg.wParam == state.timer
                    {
                        state.refresh();
                    } else {
                        unsafe {
                            DispatchMessageW(&msg);
                        }
                    }
                }
                let _ = state.end();
                requests.lock().unwrap().take();
            })
            .ok()?;
        Some(Self {
            id: rx.recv().ok()?,
            pending,
        })
    }

    fn send(&self, request: Request) -> bool {
        let mut pending = self.pending.lock().unwrap();
        if pending.is_some() {
            return false;
        }
        *pending = Some(request);
        if unsafe { PostThreadMessageW(self.id, WAKE, 0, 0) } == 0 {
            pending.take();
            return false;
        }
        true
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_shared_dragging() -> i32 {
    i32::from(DRAGGING.load(Ordering::Acquire))
}

/// # Safety
/// The host lends the UTF-16 label and writable reply only for this call.
/// Authorization, secure desktop routing and display validation precede it.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_shared_pointer(
    kind: i32,
    button: i32,
    delta: i32,
    x: i32,
    y: i32,
    label: *const u16,
    length: i32,
    out: &mut Reply,
) -> i32 {
    *out = Reply::default();
    if !(MOVE..=END).contains(&kind)
        || (matches!(kind, DOWN | UP | CLICK) && !(1..=3).contains(&button))
        || length < 0
        || (length != 0 && label.is_null())
    {
        return -1;
    }
    if kind == END && WORKER.get().is_none() {
        return 1;
    }
    let Some(worker) = WORKER.get_or_init(Worker::start) else {
        return 0;
    };
    let label = (length > 0).then(|| {
        let units = unsafe { std::slice::from_raw_parts(label, length as usize) };
        char::decode_utf16(units.iter().copied())
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .filter(|v| !v.is_control())
            .take(128)
            .collect()
    });
    let (response, rx) = mpsc::channel();
    if !worker.send(Request {
        kind,
        button,
        delta,
        point: [x, y],
        label,
        response,
    }) {
        return 0;
    }
    match rx.recv() {
        Ok(Ok(reply)) => {
            *out = reply;
            1
        }
        Ok(Err(code)) => code,
        Err(_) => 0,
    }
}

pub(super) fn on_user_desktop() -> bool {
    unsafe { crate::desktop_state::rd_capture_bound(windows_sys::core::w!("Default"), 7) == 1 }
}

#[derive(Default, Clone, Copy)]
struct Mouse {
    local: [i32; 2],
    buttons: u8,
    suppressed: u8,
    remote: u8,
    activity: i64,
    click: i64,
}
thread_local! { static MOUSE: Cell<Mouse> = Cell::default(); }

fn update(f: impl FnOnce(&mut Mouse)) {
    let mut mouse = MOUSE.get();
    f(&mut mouse);
    MOUSE.set(mouse);
    DRAGGING.store(mouse.remote != 0, Ordering::Release);
}

fn pressed() -> u8 {
    BUTTONS.into_iter().fold(0, |mask, (button, key)| {
        mask | if unsafe { GetAsyncKeyState(key) } < 0 {
            1 << button
        } else {
            0
        }
    })
}

impl Mouse {
    fn observe(&mut self, message: u32, at: [i32; 2]) -> bool {
        let bit = match message {
            WM_LBUTTONDOWN | WM_LBUTTONUP => 1 << 1,
            WM_RBUTTONDOWN | WM_RBUTTONUP => 1 << 2,
            WM_MBUTTONDOWN | WM_MBUTTONUP => 1 << 3,
            _ => 0,
        };
        let down = matches!(message, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
        if !down && self.suppressed & bit != 0 {
            self.suppressed &= !bit;
            return true;
        }
        if self.remote != 0 {
            if message == WM_MOUSEMOVE {
                let mut current = POINT::default();
                if unsafe { GetCursorPos(&mut current) } != 0 {
                    for (i, (axis, size, origin)) in [
                        (SM_XVIRTUALSCREEN, SM_CXVIRTUALSCREEN, current.x),
                        (SM_YVIRTUALSCREEN, SM_CYVIRTUALSCREEN, current.y),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let lo = unsafe { GetSystemMetrics(axis) };
                        let hi = lo
                            .saturating_add(unsafe { GetSystemMetrics(size) }.saturating_sub(1))
                            .max(lo);
                        self.local[i] = self.local[i]
                            .saturating_add(at[i].saturating_sub(origin))
                            .clamp(lo, hi);
                    }
                    self.activity += 1;
                }
            }
            if down {
                self.suppressed |= bit;
            }
            return true;
        }
        if self.local != at {
            self.local = at;
            self.activity += 1;
        }
        if down {
            self.buttons |= bit;
            self.click += 1;
            self.activity += 1;
        } else {
            self.buttons &= !bit;
        }
        false
    }
}

unsafe extern "system" fn mouse_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 && data != 0 {
        let event = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        if event.dwExtraInfo != TAG {
            let mut mouse = MOUSE.get();
            let consumed = mouse.observe(message as u32, [event.pt.x, event.pt.y]);
            MOUSE.set(mouse);
            if consumed {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

struct State {
    overlay: overlay::Overlay,
    hook: HHOOK,
    timer: usize,
    contact: Instant,
    show_drag: Option<Instant>,
    remote: rd_video::CursorPosition,
}

fn send([x, y]: [i32; 2], kind: i32, button: i32, delta: i32) -> Result<(), i32> {
    if !on_user_desktop() {
        return Err(0);
    }
    match send_pointer(kind, button, delta, x, y, true) {
        1 => Ok(()),
        code => Err(code),
    }
}

impl State {
    fn new() -> Result<Self, ()> {
        Ok(Self {
            overlay: overlay::Overlay::new()?,
            hook: null_mut(),
            timer: 0,
            contact: Instant::now(),
            show_drag: None,
            remote: rd_video::CursorPosition::default(),
        })
    }

    fn begin(&mut self) -> Result<(), i32> {
        if !on_user_desktop() {
            return Err(0);
        }
        if !self.hook.is_null() {
            return Ok(());
        }
        unsafe {
            let mut p = POINT::default();
            if GetCursorPos(&mut p) == 0 {
                return Err(0);
            }
            self.hook = SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(mouse_hook),
                GetModuleHandleW(null_mut()),
                0,
            );
            if self.hook.is_null() {
                return Err(0);
            }
            self.timer = SetTimer(null_mut(), 0, 33, None);
            if self.timer == 0 {
                self.stop();
                return Err(0);
            }
            let buttons = pressed();
            update(|m| {
                m.local = [p.x, p.y];
                m.buttons = buttons;
                m.activity += 1;
            });
        }
        Ok(())
    }

    fn handle(&mut self, req: &Request) -> Result<Reply, i32> {
        if req.kind == END {
            self.end()?;
            return Ok(Reply::default());
        }
        self.begin()?;
        self.contact = Instant::now();
        let mut applied = true;
        let Request {
            kind,
            button,
            delta,
            point,
            ..
        } = *req;
        if kind == LEAVE {
            self.remote.visible = false;
        } else if kind != POLL {
            let r = &mut self.remote;
            if !r.visible || [r.x, r.y] != point {
                r.activity += 1;
            }
            [r.x, r.y] = point;
            r.visible = true;
            if let Some(label) = &req.label {
                r.name.clone_from(label);
            }
            if matches!(kind, DOWN | CLICK) {
                r.activity += 1;
                r.click += 1;
                if MOUSE.get().buttons != 0 {
                    let actual = pressed();
                    update(|m| m.buttons &= actual);
                }
            }
            let mouse = MOUSE.get();
            let bit = 1u8.checked_shl(button as u32).unwrap_or(0);
            let plan = gesture(
                kind,
                button,
                mouse.buttons.into(),
                mouse.remote.count_ones() as i32,
                i32::from(mouse.remote & bit != 0),
            );
            applied = plan & APPLY != 0;
            if plan & FOCUS != 0 {
                super::focus::restore_for_click(point);
            }
            if plan & SEND != 0 {
                if kind == MOVE {
                    self.show_drag = None;
                }
                send(point, kind, button, delta)?;
                if plan & HOLD != 0 {
                    if mouse.remote == 0 {
                        self.show_drag = Some(Instant::now() + Duration::from_millis(80));
                    }
                    update(|m| m.remote |= bit);
                }
                if plan & RELEASE != 0 {
                    update(|m| m.remote &= !bit);
                }
                if plan & RESTORE != 0 {
                    send(MOUSE.get().local, MOVE, 1, 0)?;
                }
            }
        }
        self.overlay.cursor.update(Some(self.remote.clone()));
        if kind == POLL {
            self.overlay.warm();
        }
        if !matches!(kind, CLICK | DOWN | UP) {
            self.refresh();
        }
        let mouse = MOUSE.get();
        Ok(Reply {
            x: mouse.local[0],
            y: mouse.local[1],
            activity: mouse.activity,
            click: mouse.click,
            applied: applied.into(),
        })
    }

    fn refresh(&mut self) {
        if self.hook.is_null() {
            return;
        }
        if self.contact.elapsed() >= Duration::from_secs(3) || !on_user_desktop() {
            let _ = self.end();
            return;
        }
        let m = MOUSE.get();
        if m.remote != 0 && self.show_drag.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let local = (m.remote != 0).then_some(m.local);
        if self.remote.visible || local.is_some() {
            self.overlay.draw([self.remote.x, self.remote.y], local);
        } else {
            self.overlay.hide();
        }
    }

    fn stop(&mut self) {
        unsafe {
            if self.timer != 0 {
                KillTimer(null_mut(), self.timer);
                self.timer = 0;
            }
            if !self.hook.is_null() {
                UnhookWindowsHookEx(self.hook);
                self.hook = null_mut();
            }
        }
        update(|m| {
            m.buttons = 0;
            m.suppressed = 0;
        });
        self.overlay.hide();
        self.overlay.cursor = rd_video::Cursor::default();
        self.remote.name.clear();
        self.remote.visible = false;
        self.show_drag = None;
    }

    fn end(&mut self) -> Result<(), i32> {
        // Keep refused releases in the ledger for the host watchdog to retry.
        let mouse = MOUSE.get();
        let mut result = Ok(());
        for (button, _) in BUTTONS {
            let bit = 1 << button;
            if mouse.remote & bit != 0 {
                match send([self.remote.x, self.remote.y], UP, button, 0) {
                    Ok(()) => update(|m| m.remote &= !bit),
                    Err(code) => result = Err(code),
                }
            }
        }
        if mouse.remote != 0 && result.is_ok() {
            result = send(MOUSE.get().local, MOVE, 1, 0);
        }
        self.stop();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drag_owner_suppresses_competing_press_and_its_matching_release() {
        let mut m = Mouse::default();
        assert!(!m.observe(WM_LBUTTONDOWN, [20, 1]));
        assert_eq!(gesture(DOWN, 1, m.buttons.into(), 0, 0), 0);
        assert!(!m.observe(WM_LBUTTONUP, [20, 1]));
        m.remote = 1 << 1;
        assert!(m.observe(WM_RBUTTONDOWN, [9, 0]));
        m.remote = 0;
        assert!(m.observe(WM_RBUTTONUP, [9, 0]));
        assert_eq!(
            (m.click, m.local, m.buttons, m.suppressed),
            (1, [20, 1], 0, 0)
        );
    }
}
