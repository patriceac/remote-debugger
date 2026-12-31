//! Ordinary input stays in the foreground window's message loop. A focused
//! Windows viewer also handles the shortcuts normally consumed by the shell.
use crate::{App, Event, draw::Rect, model::*};
use rd_controller::{Geometry, InputEvent as Input, InputTarget, MouseButton};
use rd_video::CursorPosition;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::ClientToScreen,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
#[derive(Default)]
pub struct InputState {
    pub focused: bool,
    shortcuts: Option<crate::window::ViewerShortcuts>,
    held: std::collections::HashSet<u16>,
    next_keepalive: Option<Instant>,
    text: LayoutText,
    queue: Option<Queue>,
    id: u64,
    buttons: u8,
    drag_origin: Option<(i32, i32, mpsc::Receiver<()>)>,
    inside: bool,
    last_move: Option<(i32, i32, Instant)>,
    next_pointer: Option<Instant>,
    pending: bool,
    confirmed_pointer: Option<i64>,
}
#[derive(Default)]
struct LayoutText {
    pressed: std::collections::HashSet<u16>,
    dead: HKL,
}

impl LayoutText {
    fn shortcut(state: &[u8; 256]) -> bool {
        let held = |vk: u16| state[vk as usize] & 0x80 != 0;
        held(VK_LWIN) || held(VK_RWIN) || (held(VK_CONTROL) || held(VK_MENU)) && !held(VK_RMENU)
    }

    fn clear_dead(&mut self) {
        if self.dead.is_null() {
            return;
        }
        // Clear only the composition started by this viewer, so that a
        // pending accent cannot leak into a local field after losing focus.
        let mut units = [0; 8];
        for _ in 0..4 {
            if unsafe {
                ToUnicodeEx(
                    VK_SPACE.into(),
                    0x39,
                    [0; 256].as_ptr(),
                    units.as_mut_ptr(),
                    8,
                    0,
                    self.dead,
                )
            } >= 0
            {
                break;
            }
        }
        self.dead = std::ptr::null_mut();
    }
}
impl Drop for LayoutText {
    fn drop(&mut self) {
        self.clear_dead();
    }
}
impl InputState {
    fn holding(&self) -> bool {
        self.buttons != 0 || !self.held.is_empty()
    }

    fn keepalive_due(&mut self, now: Instant) -> bool {
        if !self.holding() {
            self.next_keepalive = None;
            return false;
        }
        let next = self
            .next_keepalive
            .get_or_insert(now + Duration::from_millis(750));
        if now < *next {
            return false;
        }
        *next = now + Duration::from_millis(750);
        true
    }

    // Match RemoteScreenView. Repeated WM_MOUSEMOVE from repaints must
    // not displace a key or button event from the bounded input queue.
    fn should_move(&mut self, x: i32, y: i32, now: Instant) -> bool {
        if self.last_move.is_some_and(|(last_x, last_y, at)| {
            (x, y) == (last_x, last_y)
                || now.saturating_duration_since(at) < Duration::from_millis(33)
        }) {
            return false;
        }
        self.last_move = Some((x, y, now));
        true
    }
}
type Queued = (InputTarget, Input, Option<mpsc::Sender<()>>);
struct Queue {
    tx: mpsc::SyncSender<Queued>,
    stop: Arc<AtomicBool>,
    owner: InputTarget,
}
impl Drop for Queue {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release)
    }
}
pub struct ResultEvent {
    epoch: u64,
    pointer: bool,
    down: bool,
    result: io::Result<Option<CursorPosition>>,
}
pub(crate) fn map_pixel(
    rect: Rect,
    encoded: (i32, i32),
    g: &Geometry,
    x: i32,
    y: i32,
) -> Option<(i32, i32)> {
    let (iw, ih) = encoded;
    if rect.2 <= 0 || rect.3 <= 0 || iw <= 0 || ih <= 0 || g.width <= 0 || g.height <= 0 {
        return None;
    }
    let zoom = (rect.2 as f32 / iw as f32).min(rect.3 as f32 / ih as f32);
    let (width, height) = ((iw as f32 * zoom) as i32, (ih as f32 * zoom) as i32);
    let left = rect.0 + (rect.2 - width) / 2;
    let top = rect.1 + (rect.3 - height) / 2;
    if x < left || y < top || x >= left + width || y >= top + height {
        return None;
    }
    Some((
        g.x + (((x - left) as i64 * g.width as i64) / width as i64) as i32,
        g.y + (((y - top) as i64 * g.height as i64) / height as i64) as i32,
    ))
}
impl App {
    // Called before TranslateMessage, exclusively for this foreground
    // viewer. Each key gets a single translation, including dead keys.
    pub fn viewer_text(&mut self, msg: &MSG) -> bool {
        self.discard_replaced_input();
        let vk = msg.wParam as u16;
        if msg.hwnd != self.hwnd
            || !self.input.focused
            || self.view.focus.is_some()
            || self.view.viewer.phone
            || self.active_picture().is_none()
        {
            return false;
        }
        let windows_key = self.input.held.contains(&VK_LWIN) || self.input.held.contains(&VK_RWIN);
        let text = &mut self.input.text;
        if matches!(msg.message, WM_KEYUP | WM_SYSKEYUP) {
            return text.pressed.remove(&vk);
        }
        let previous = text.pressed.contains(&vk);
        if msg.lParam & (1 << 30) != 0 && !previous {
            return false;
        }
        let mut state = [0; 256];
        let layout = unsafe { GetKeyboardLayout(0) };
        if text.dead != layout {
            text.clear_dead();
        }
        if windows_key
            || layout.is_null()
            || unsafe { GetKeyboardState(state.as_mut_ptr()) } == 0
            || LayoutText::shortcut(&state)
        {
            return previous;
        }
        let mut units = [0; 8];
        let n = unsafe {
            ToUnicodeEx(
                vk.into(),
                ((msg.lParam >> 16) & 255) as u32,
                state.as_ptr(),
                units.as_mut_ptr(),
                8,
                0,
                layout,
            )
        };
        if n < 0 {
            text.dead = layout;
        } else {
            if n == 0 || n > 8 {
                return previous;
            }
            text.dead = std::ptr::null_mut();
            units[n as usize..].fill(0);
            if units[..n as usize]
                .iter()
                .any(|u| *u < 32 || (127..=159).contains(u))
            {
                return previous;
            }
        }
        text.pressed.insert(vk);
        if n > 0 {
            self.send_user_input(Input::Characters(units));
        }
        true
    }

    pub fn release_keys(&mut self) {
        if let Some(p) = &self.playback
            && (self.input.queue.is_some() || self.local.viewer_busy)
        {
            p.session.release_input()
        }
        self.clear_local_input();
    }

    // The transport already closed the old input channel on a desktop or
    // stream change. Do not let its delayed reply close the replacement.
    fn discard_replaced_input(&mut self) {
        if let Some(queue) = &self.input.queue
            && self
                .playback
                .as_ref()
                .is_none_or(|p| !p.session.current_input_view(&queue.owner))
        {
            self.clear_local_input();
        }
    }
    fn clear_local_input(&mut self) {
        self.local.viewer_frame = None;
        if self.input.buttons != 0 {
            unsafe {
                ReleaseCapture();
            }
        }
        let id = self.input.id.wrapping_add(1);
        self.input = InputState {
            id,
            confirmed_pointer: self.input.confirmed_pointer,
            ..Default::default()
        };
    }
    pub(super) fn active_picture(&self) -> Option<&crate::playback::Picture> {
        let v = &self.view;
        if self.view_only
            || v.viewer.view_only
            || self.closing
            || v.page != Page::Screen
            || !v.status.connected
            || v.status.ending
            || !v.viewer.prefs.control
            || !v.viewer.input_allowed
            || v.modal
            || v.chat.open
            || self.local.hidden_since.is_some()
            || self.minimized
            || v.dropdown.is_some()
            || unsafe { GetForegroundWindow() } != self.hwnd
        {
            return None;
        }
        let p = self.playback.as_ref()?;
        if !p.fresh() || p.session.reconnecting() {
            return None;
        }
        p.picture.as_ref().filter(|pic| {
            !pic.transition
                // Wait for this desktop and layout to paint once. A new
                // frame in the same view must not interrupt a held key.
                && p.last_drawn.is_some_and(|(epoch, _)| epoch == p.epoch)
                && pic
                    .input_target
                    .as_ref()
                    .is_some_and(|target| target.is_sign_in() == pic.signed_out && p.session.current_input_view(target))
                && pic.generation == v.viewer.desktop
        })
    }
    fn send_user_input(&mut self, event: Input) -> bool {
        let Some(target) = self.active_picture().and_then(|f| f.input_target.clone()) else {
            return false;
        };
        if self.input.queue.is_none() {
            let Some(p) = &self.playback else {
                return false;
            };
            let session = p.session.clone();
            let (tx, rx) = mpsc::sync_channel::<Queued>(96);
            let stop = Arc::new(AtomicBool::new(false));
            self.input.queue = Some(Queue {
                tx,
                stop: stop.clone(),
                owner: target.clone(),
            });
            let sender = self.tx.clone();
            let epoch = self.input.id;
            thread::spawn(move || {
                let mut held = None;
                while let Some((mut target, mut event, ack)) =
                    held.take().or_else(|| rx.recv().ok())
                {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    while matches!(event, Input::Move { .. }) {
                        match rx.try_recv() {
                            Ok((next, e @ Input::Move { .. }, None)) => {
                                target = next;
                                event = e
                            }
                            Ok(other) => {
                                held = Some(other);
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let result = session.send_viewer_event(&target, event).map(|data| {
                        data.get("cursor")
                            .and_then(|v| serde_json::from_value(v.clone()).ok())
                    });
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let failed = result.is_err();
                    if !failed && let Some(ack) = ack {
                        let _ = ack.send(());
                    }
                    if sender
                        .send(Event::Input(ResultEvent {
                            epoch,
                            pointer: event == Input::Pointer,
                            down: matches!(event, Input::Down { .. }),
                            result,
                        }))
                        .is_err()
                        || failed
                    {
                        break;
                    }
                }
            });
        }
        let ack = if let Input::Down {
            x,
            y,
            button: MouseButton::Left,
        } = event
            && !target.is_sign_in()
            && !self.view.viewer.phone
        {
            let (tx, rx) = mpsc::channel();
            self.input.drag_origin = Some((x, y, rx));
            Some(tx)
        } else {
            None
        };
        let queued = self
            .input
            .queue
            .as_ref()
            .is_some_and(|q| q.tx.try_send((target, event, ack)).is_ok());
        if !queued {
            self.release_keys();
        }
        queued
    }
    fn viewer_key(&mut self, vk: u16, down: bool, extended: bool) -> bool {
        if self.active_picture().is_none() {
            self.release_keys();
            return false;
        }
        if down {
            self.input.held.insert(vk);
        } else if !self.input.held.remove(&vk) {
            // This key was pressed locally before entry or in an earlier view.
            return false;
        }
        self.send_user_input(Input::Key {
            virtual_key: vk,
            down,
            extended,
        })
    }

    pub(super) fn shell_shortcut(&mut self, vk: u16, down: bool, extended: bool) -> bool {
        if !self.input.focused
            || self.view.focus.is_some()
            || self.view.viewer.phone
            || unsafe { GetFocus() } != self.hwnd
            || self.active_picture().is_none()
        {
            return false;
        }
        if !self
            .input
            .shortcuts
            .as_mut()
            .is_some_and(|s| s.claim(vk, down))
        {
            return false;
        }
        self.viewer_key(vk, down, extended);
        true
    }
    pub fn input_reply(&mut self, reply: ResultEvent) {
        self.discard_replaced_input();
        if reply.epoch != self.input.id {
            return;
        }
        if reply.pointer {
            self.input.pending = false;
        }
        match reply.result {
            Ok(mut cursor) => {
                if reply.down && self.input.confirmed_pointer != Some(self.local.generation) {
                    self.input.confirmed_pointer = Some(self.local.generation);
                    self.report_event("pointer_accepted", None);
                }
                if let Some(pos) = &mut cursor
                    && let Some(peer) = &self.active_peer
                    && let Some(name) = self.view.device_cursor_name(&peer.fingerprint)
                {
                    pos.name = name.to_owned();
                }
                if let Some(p) = &mut self.playback
                    && (reply.pointer || cursor.is_some())
                {
                    p.cursor.update(cursor);
                }
                self.view.viewer.notice.clear();
            }
            Err(error) => {
                if reply.down && rd_controller::input_declined(&error) {
                    self.report_event("pointer_declined", None);
                } else if !reply.pointer {
                    self.report_event("input_failed", Some(&error));
                }
                self.release_keys();
                self.view.viewer.notice = self.view.text("RestoringControl").into();
            }
        }
    }
    pub fn viewer_attention(&mut self) {
        use rd_controller::PhoneAction::*;
        let Some(pic) = self.active_picture() else {
            return;
        };
        if pic.signed_out || self.input.holding() {
            return;
        }
        if !self.view.viewer.phone {
            self.send_user_input(Input::SecureAttention);
            return;
        }
        let options = [
            ("Back", Back),
            ("Home", Home),
            ("Overview", Overview),
            ("Notifications", Notifications),
            ("Quick settings", QuickSettings),
        ];
        let b = self.view.viewer.attention.scaled(self.dpi);
        let mut pos = POINT {
            x: b.left,
            y: b.bottom,
        };
        let choice = unsafe {
            if ClientToScreen(self.hwnd, &mut pos) == 0 {
                return;
            }
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            for (i, (caption, _)) in options.iter().enumerate() {
                AppendMenuW(menu, MF_STRING, i + 1, crate::draw::wide(caption).as_ptr());
            }
            let chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                pos.x,
                pos.y,
                0,
                self.hwnd,
                std::ptr::null(),
            );
            DestroyMenu(menu);
            chosen
        };
        // A popup can stay open across a session change. Recheck the live frame.
        self.update_picture();
        if choice > 0
            && let Some(&(_, action)) = options.get((choice - 1) as usize)
        {
            self.send_user_input(Input::Phone(action));
        }
    }
    pub fn pointer_tick(&mut self) {
        self.discard_replaced_input();
        if self.active_picture().is_none() {
            if self.input.queue.is_some() {
                self.release_keys()
            }
            return;
        }
        if self.view.viewer.phone || !self.input.focused {
            return;
        }
        let now = Instant::now();
        if self.input.keepalive_due(now) && !self.send_user_input(Input::KeepAlive) {
            return;
        }
        if self.input.pending || self.active_picture().is_some_and(|p| p.signed_out) {
            return;
        }
        if self.input.next_pointer.is_some_and(|t| t > now) {
            return;
        }
        self.input.next_pointer = Some(
            now + Duration::from_millis(if self.view.status.route == "Relay" {
                350
            } else {
                100
            }),
        );
        self.input.pending = self.send_user_input(Input::Pointer);
    }
    pub fn viewer_input(&mut self, msg: u32, wp: WPARAM, lp: LPARAM, point: POINT) -> bool {
        if self.view.page != Page::Screen || self.view.modal || self.view.chat.open {
            return false;
        }
        self.discard_replaced_input();
        if matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
            let vk = wp as u16;
            if vk == VK_F12
                && unsafe {
                    GetKeyState(VK_CONTROL as _) < 0
                        && (GetKeyState(VK_MENU as _) < 0 || GetKeyState(VK_SHIFT as _) < 0)
                }
            {
                if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) && lp & (1 << 30) == 0 {
                    self.release_keys();
                    self.set_fullscreen(!self.view.full)
                }
                return true;
            }
            if !self.input.focused
                || self.view.focus.is_some()
                || matches!(vk, VK_LWIN | VK_RWIN)
                || vk == VK_F4 && msg == WM_SYSKEYDOWN
            {
                return false;
            }
            return self.viewer_key(
                vk,
                matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN),
                lp & (1 << 24) != 0,
            );
        }
        if !matches!(
            msg,
            WM_MOUSEMOVE
                | WM_MOUSEWHEEL
                | WM_LBUTTONDOWN
                | WM_RBUTTONDOWN
                | WM_MBUTTONDOWN
                | WM_LBUTTONUP
                | WM_RBUTTONUP
                | WM_MBUTTONUP
                | WM_LBUTTONDBLCLK
                | WM_MBUTTONDBLCLK
                | WM_RBUTTONDBLCLK
        ) {
            return false;
        }
        let x = point.x * 96 / self.dpi as i32;
        let y = point.y * 96 / self.dpi as i32;
        if self.view.files.viewer_drag_pending() {
            // Never release the remote button over a possible destination
            // while waiting for Explorer to acknowledge drag cancellation.
            return true;
        }
        if msg == WM_MOUSEMOVE
            && self.input.buttons == 1
            && wp & 1 != 0
            && !self.view.viewer_area.contains(x, y)
            && let Some((start_x, start_y, ack)) = self.input.drag_origin.take()
            && let Some(target) = self
                .active_picture()
                .and_then(|pic| pic.input_target.clone())
            && self.export_viewer(start_x, start_y, ack, target)
        {
            return true;
        }
        let movable =
            (!self.view.full || y >= self.view.viewer.bar) && self.view.hit(x, y).is_none();
        let coords = if movable {
            self.active_picture().and_then(|pic| {
                let b = self.view.viewer_area.scaled(self.dpi);
                map_pixel(
                    Rect(b.left, b.top, b.right - b.left, b.bottom - b.top),
                    (pic.frame.width as i32, pic.frame.height as i32),
                    &pic.geometry,
                    point.x,
                    point.y,
                )
            })
        } else {
            None
        };
        let Some((x, y)) = coords else {
            if msg == WM_LBUTTONDOWN
                && self.view.hit(x, y) == Some(Action::Attention)
                && !self.input.holding()
            {
                // Leave the current grant intact until the button's matching up.
                self.input.focused = false;
                self.input.shortcuts = None;
                self.input.text = LayoutText::default();
                return false;
            }
            if msg == WM_MOUSEMOVE && self.input.inside {
                self.input.last_move = None;
                if !self.view.viewer.phone
                    && self.input.buttons == 0
                    && !self.active_picture().is_some_and(|p| p.signed_out)
                {
                    self.send_user_input(Input::PointerLeave);
                }
                self.input.inside = false;
            }
            if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN)
                || (self.input.buttons != 0
                    && matches!(msg, WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP))
            {
                self.release_keys();
            }
            return false;
        };
        if self.view.pressed.is_some() {
            return false;
        }
        self.input.inside = true;
        let (button, mask) = match msg {
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK => (MouseButton::Left, 1),
            WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK => (MouseButton::Right, 2),
            _ => (MouseButton::Middle, 4),
        };
        let input = match msg {
            WM_MOUSEMOVE => {
                if self.view.pointer.take().is_some() {
                    self.dirty = true;
                }
                if self.view.viewer.phone && self.input.buttons == 0 {
                    return false;
                }
                if !self.input.should_move(x, y, Instant::now()) {
                    return true;
                }
                Input::Move { x, y }
            }
            WM_MOUSEWHEEL => Input::Wheel {
                x,
                y,
                delta: (wp >> 16) as i16 as i32,
            },
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                if self.input.buttons & mask == 0 {
                    return false;
                }
                self.input.buttons &= !mask;
                self.input.drag_origin = None;
                if self.input.buttons == 0 {
                    unsafe {
                        ReleaseCapture();
                    }
                }
                Input::Up { x, y, button }
            }
            _ => {
                self.view.focus = None;
                if !self.input.focused && !self.view.viewer.phone {
                    let Some(shortcuts) = crate::window::ViewerShortcuts::install() else {
                        self.release_keys();
                        self.view.viewer.notice = self.view.text("RestoringControl").into();
                        self.dirty = true;
                        return true;
                    };
                    self.input.shortcuts = Some(shortcuts);
                    for vk in [VK_SHIFT, VK_CONTROL, VK_MENU] {
                        if unsafe { GetKeyState(vk as _) } < 0 && !self.viewer_key(vk, true, false)
                        {
                            return true;
                        }
                    }
                }
                self.input.focused = true;
                self.input.buttons |= mask;
                unsafe {
                    SetCapture(self.hwnd);
                }
                Input::Down { x, y, button }
            }
        };
        self.send_user_input(input)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keepalive_only_while_holding_remote_input() {
        let mut input = InputState::default();
        let start = Instant::now();
        input.held.insert(VK_CONTROL);
        assert!(!input.keepalive_due(start));
        assert!(!input.keepalive_due(start + Duration::from_millis(749)));
        assert!(input.keepalive_due(start + Duration::from_millis(750)));
        input.held.clear();
        assert!(!input.keepalive_due(start + Duration::from_secs(2)));
        input.buttons = 1;
        assert!(!input.keepalive_due(start + Duration::from_secs(3)));
        assert!(input.keepalive_due(start + Duration::from_secs(4)));
    }
    #[test]
    fn altgr_types_text_while_ordinary_shortcuts_use_virtual_keys() {
        let mut state = [0; 256];
        state[VK_SHIFT as usize] = 128;
        assert!(!LayoutText::shortcut(&state));
        state[VK_CONTROL as usize] = 128;
        assert!(LayoutText::shortcut(&state));
        state[VK_MENU as usize] = 128;
        assert!(LayoutText::shortcut(&state));
        state[VK_RMENU as usize] = 128;
        assert!(!LayoutText::shortcut(&state));
        state[VK_LWIN as usize] = 128;
        assert!(LayoutText::shortcut(&state));
    }
    #[test]
    fn moving_pointer_ignores_repaints_and_leaves_room_for_buttons() {
        let mut input = InputState::default();
        let now = Instant::now();
        assert!(input.should_move(20, 25, now));
        assert!(!input.should_move(21, 25, now + Duration::from_millis(32)));
        assert!(input.should_move(21, 25, now + Duration::from_millis(33)));
        assert!(!input.should_move(21, 25, now + Duration::from_secs(3)));
        input.last_move = None;
        assert!(input.should_move(21, 25, now + Duration::from_secs(3)));
    }
    #[test]
    fn scaled_content_excludes_letterbox_and_preserves_monitor_origin() {
        let g = Geometry {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
            layout_id: "primary".into(),
        };
        let map = |x, y| map_pixel(Rect(20, 25, 960, 640), (1280, 720), &g, x, y);
        assert!(map(30, 74).is_none());
        assert_eq!(map(20, 75), Some((-1920, 0)));
        assert_eq!(map(500, 345), Some((-960, 540)));
        assert!(map(980, 75).is_none());
    }
}
