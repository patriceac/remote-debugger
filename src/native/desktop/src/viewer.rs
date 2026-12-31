//! Controller display options belong to one enrolled device. The layout and
//! resource scales follow the existing Windows viewer at the current DPI.
use crate::{App, Event, charts::Charts, draw::*, model::*, preferences::ViewerPreferences};
use serde_json::Value;
use std::{
    io,
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[derive(Default)]
pub struct Viewer {
    pub prefs: ViewerPreferences,
    pub view_only: bool,
    pub charts: Charts,
    pub client_width: i32,
    pub chart_bounds: Rect,
    pub retry: bool,
    pub desktop_paused: bool,
    waiting_for_desktop: Option<&'static str>,
    pub warning: ReconnectWarning,
    pub desktop: i64,
    pub tools: bool,
    pub available: rd_controller::ToolAvailability,
    pub phone: bool,
    pub clipboard: bool,
    pub input_allowed: bool,
    pub(crate) sign_in: bool,
    pub monitors: Vec<(i32, bool)>,
    pub monitor: i32,
    pub monitor_focus: usize,
    monitor_top: usize,
    monitor_rows: usize,
    pub selection: Rect,
    pub attention: Rect,
    pub header: i32,
    pub loading: bool,
    pub next_sample: Option<Instant>,
    pub bar: i32,
    bar_pixels: i32,
    pub notice: String,
}
/// Match ReconnectNotice. A new attempt can change the text, but does not
/// restart the two-second delay. This clock only drives presentation.
#[derive(Default)]
pub struct ReconnectWarning {
    since: Option<Instant>,
    session: bool,
    visible: bool,
}
impl ReconnectWarning {
    pub fn interrupt(&mut self, now: Instant, session: bool) {
        self.since.get_or_insert(now);
        self.session = session;
    }
    pub fn recover(&mut self) {
        *self = Self::default();
    }
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.visible
            || !self
                .since
                .is_some_and(|t| now.duration_since(t) >= Duration::from_secs(2))
        {
            return false;
        }
        self.visible = true;
        true
    }
    fn label(&self) -> Option<&'static str> {
        self.visible.then_some(if self.session {
            "SessionRetrying"
        } else {
            "ReconnectingStream"
        })
    }
}
#[derive(Default)]
pub struct Full {
    placement: Option<WINDOWPLACEMENT>,
    style: isize,
    reveal_until: Option<Instant>,
    start: Option<Instant>,
    from: f32,
    direction: bool,
    position: f32,
}
impl Full {
    fn reveal(&mut self) {
        self.reveal_until = Some(Instant::now() + Duration::from_secs(1))
    }
    fn update(&mut self, height: i32) -> i32 {
        let now = Instant::now();
        let show = self.reveal_until.is_some_and(|t| t > now);
        if self.direction != show {
            self.direction = show;
            self.start = Some(now);
            self.from = self.position;
        }
        let t = self
            .start
            .map(|s| (s.elapsed().as_secs_f32() * 5.).clamp(0., 1.))
            .unwrap_or_default();
        self.position =
            self.from + ((if show { 1. } else { 0. }) - self.from) * (1. - (1. - t).powi(3));
        height + ((self.position - 1.) * height as f32).round_ties_even() as i32
    }
}
impl Viewer {
    pub fn files_allowed(&self) -> bool {
        self.tools && self.available.files
    }

    fn selected_monitor(&self) -> usize {
        self.monitors
            .iter()
            .position(|&(id, _)| id == self.monitor)
            .unwrap_or_default()
    }
    fn monitor_highlight(&mut self, desired: usize) {
        let length = self.monitors.len().max(1);
        let rows = self.monitor_rows.max(1);
        self.monitor_focus = desired.min(length - 1);
        self.monitor_top = self
            .monitor_top
            .min(length.saturating_sub(rows))
            .min(self.monitor_focus);
        self.monitor_top = self
            .monitor_top
            .max((self.monitor_focus + 1).saturating_sub(rows));
    }
    fn monitor_move(&mut self, key: u16) -> bool {
        let here = self.monitor_focus;
        let page = self.monitor_rows.saturating_sub(1).max(1);
        let destination = match key {
            VK_HOME => 0,
            VK_END => self.monitors.len().saturating_sub(1),
            VK_UP | VK_LEFT => here.saturating_sub(1),
            VK_DOWN | VK_RIGHT => here + 1,
            VK_PRIOR => here.saturating_sub(page),
            VK_NEXT => here + page,
            _ => return false,
        };
        self.monitor_highlight(destination);
        true
    }
}
pub enum Info {
    Monitors(io::Result<Value>),
    System(io::Result<Value>),
}
impl App {
    pub fn init_viewer(&mut self) {
        let Some(peer) = self.active_peer.as_ref() else {
            return;
        };
        let mut preferences = ViewerPreferences::load(&self.view.root, &peer.fingerprint);
        // Observing a stream must leave per-device control and sharing choices intact.
        if self.view_only {
            preferences.control = false;
            preferences.clipboard = false;
        }
        self.view.viewer = Viewer {
            prefs: preferences,
            view_only: self.view_only,
            phone: peer.platform == "android",
            desktop: -1,
            ..Default::default()
        };
        if let Some(p) = &mut self.playback {
            p.economy = preferences.relay_economy;
        }
        self.viewer_tick();
    }
    pub fn viewer_tick(&mut self) {
        let Some(p) = &self.playback else { return };
        if self.view.status.ending {
            return;
        }
        let Ok((current, permitted)) = p.session.viewer_heartbeat() else {
            return;
        };
        let generation = current["desktopGeneration"].as_i64().unwrap_or_default();
        let ready = crate::playback::ready_desktop(&current).is_some();
        let tools = ready
            && current["signedOut"] != true
            && current["screenShareOnly"] != true
            && !self.view.viewer.phone;
        let v = &mut self.view.viewer;
        let available = rd_controller::ToolAvailability::from_heartbeat(&current);
        let clipboard = tools && current["clipboardAvailable"] == true;
        if v.available != available || v.clipboard != clipboard {
            if v.available.files && !available.files {
                self.view.files.reset();
            }
            if v.available.files != available.files
                || v.available.maintenance != available.maintenance
            {
                self.view.diagnostics = Default::default();
            }
            v.available = available;
            v.clipboard = clipboard;
            self.dirty = true;
        }
        let allowed = ready && !self.view_only && permitted;
        let sign_in = current["signedOut"] == true;
        // A receiver can support handoff but still be waiting for a local
        // Windows login without a usable progress image.
        let waiting = match (p.waiting_for_picture(), sign_in, ready) {
            (true, true, _) => Some("WaitingForLockScreen"),
            (true, false, false) => Some("WaitingForUserDesktop"),
            _ => None,
        };
        if v.waiting_for_desktop != waiting {
            v.waiting_for_desktop = waiting;
            self.dirty = true;
        }
        if (v.sign_in, v.input_allowed) != (sign_in, allowed) {
            v.sign_in = sign_in;
            v.input_allowed = allowed;
            self.dirty = true;
        }
        if v.retry != p.retry {
            v.retry = p.retry;
            self.dirty = true
        }
        let visible =
            !self.minimized && self.local.hidden_since.is_none() && self.view.page != Page::Give;
        if v.desktop != generation || v.tools != tools {
            if v.desktop != generation {
                v.warning.recover();
                v.notice.clear();
            }
            self.view.files.reset();
            self.view.diagnostics = Default::default();
            v.tools = tools;
            v.desktop = generation;
            v.charts = Default::default();
            v.monitors.clear();
            v.monitor = p.monitor;
            v.loading = false;
            v.next_sample = None;
            v.monitor_focus = 0;
            v.monitor_top = 0;
            if self.view.dropdown == Some(Action::Monitor) {
                self.view.dropdown = None
            }
            self.dirty = true;
            if tools {
                let session = p.session.clone();
                let tx = self.tx.clone();
                let id = self.local.generation;
                thread::spawn(move || {
                    let _ = tx.send(Event::Viewer(
                        id,
                        generation,
                        Info::Monitors(session.monitors()),
                    ));
                });
            }
        }
        if self.view.page == Page::Files && !v.files_allowed()
            || !tools && matches!(self.view.page, Page::Processes | Page::Diagnostics)
        {
            self.view.set_page(Page::Screen);
            self.start_video();
            return;
        }
        let direct = matches!(p.session.route().as_str(), "Direct LAN" | "Direct WAN");
        if !(visible && direct && tools) && !v.charts.is_stale() {
            v.charts.stale();
            self.dirty = true;
        }
        if visible
            && direct
            && tools
            && !v.loading
            && v.next_sample.is_none_or(|t| Instant::now() >= t)
        {
            v.loading = true;
            let tx = self.tx.clone();
            let id = self.local.generation;
            let session = p.session.clone();
            thread::spawn(move || {
                let _ = tx.send(Event::Viewer(
                    id,
                    generation,
                    Info::System(session.system()),
                ));
            });
        }
    }
    pub fn viewer_reply(&mut self, id: i64, desktop: i64, r: Info) {
        if self.local.generation != id
            || self.playback.is_none()
            || self.view.status.ending
            || !self.view.viewer.tools
            || self.view.viewer.desktop != desktop
        {
            return;
        }
        let v = &mut self.view.viewer;
        match r {
            Info::Monitors(Ok(value)) => {
                if let Some(rows) = value.as_array() {
                    v.monitors = rows
                        .iter()
                        .enumerate()
                        .take(64)
                        .filter_map(|(n, item)| {
                            let index =
                                i32::try_from(item["index"].as_i64().unwrap_or(n as i64)).ok()?;
                            (0..=255)
                                .contains(&index)
                                .then_some((index, item["primary"] == true))
                        })
                        .collect();
                    v.monitor_highlight(v.selected_monitor());
                }
            }
            Info::Monitors(Err(_)) => {}
            Info::System(reply) => {
                v.loading = false;
                v.next_sample = Some(Instant::now() + Duration::from_secs(5));
                match reply {
                    Ok(sample) => {
                        v.charts.accept(&sample);
                        self.tools_sample(&sample);
                    }
                    Err(_) => v.charts.stale(),
                }
            }
        }
    }
    pub fn viewer_action(&mut self, action: Action) {
        let Some(p) = &mut self.playback else { return };
        let v = &mut self.view.viewer;
        match action {
            Action::FullScreen => self.set_fullscreen(!self.view.full),
            Action::Monitor => {
                self.view.dropdown = if self.view.dropdown == Some(Action::Monitor) {
                    None
                } else {
                    Some(Action::Monitor)
                };
                self.view.focus = Some(Action::Monitor);
                v.monitor_highlight(v.selected_monitor());
            }
            Action::MonitorAt(index) => {
                self.view.dropdown = None;
                self.view.focus = Some(Action::Monitor);
                v.monitor_highlight(index);
                if let Some(&(number, _)) = v.monitors.get(index)
                    && number != p.monitor
                {
                    v.monitor = number;
                    p.monitor = number;
                    self.start_video();
                }
            }
            Action::Input if !v.input_allowed => {}
            Action::Input | Action::Clipboard if self.view_only => {}
            Action::Input | Action::Clipboard | Action::Economy => {
                match action {
                    Action::Input => v.prefs.control = !v.prefs.control,
                    Action::Clipboard if v.clipboard => v.prefs.clipboard = !v.prefs.clipboard,
                    Action::Economy
                        if self.view.status.route == "Relay"
                            && !v.retry
                            && !self.view.status.ending =>
                    {
                        v.prefs.relay_economy = !v.prefs.relay_economy;
                        p.economy = v.prefs.relay_economy;
                    }
                    _ => return,
                }
                if !self.isolated
                    && !self.view_only
                    && let Some(peer) = &self.active_peer
                    && let Err(e) = v.prefs.save(&self.view.root, &peer.fingerprint)
                {
                    v.notice = e.to_string()
                }
                if action == Action::Economy {
                    self.start_video()
                }
            }
            _ => {}
        }
    }
    // Keep the drop-down's keyboard focus and wheel entirely local. A change
    // only goes through the normal, explicit monitor selection action.
    pub fn monitor_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM, x: i32, y: i32) -> bool {
        if self.view.modal || self.view.full || self.view.page != Page::Screen {
            return false;
        }
        let open = self.view.dropdown == Some(Action::Monitor);
        if !open && self.view.focus != Some(Action::Monitor) {
            return false;
        }
        if open {
            match msg {
                WM_KILLFOCUS | WM_CANCELMODE => {
                    self.view.dropdown = None;
                    self.dirty = true;
                    return false;
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
                    if !matches!(
                        self.view.hit(x, y),
                        Some(Action::Monitor | Action::MonitorAt(_))
                    ) =>
                {
                    self.view.dropdown = None;
                    self.view.pressed = None;
                    self.dirty = true;
                    return true;
                }
                WM_MOUSEMOVE => {
                    if let Some(Action::MonitorAt(i)) = self.view.hit(x, y)
                        && i != self.view.viewer.monitor_focus
                    {
                        self.view.viewer.monitor_highlight(i);
                        self.dirty = true;
                    }
                    return false;
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wp >> 16) as i16 as i32) / 120;
                    let next = (self.view.viewer.monitor_focus as i32 - delta).max(0) as usize;
                    self.view.viewer.monitor_highlight(next);
                    self.dirty = true;
                    return true;
                }
                _ => {}
            }
        }
        if !matches!(msg, WM_SYSKEYDOWN | WM_KEYDOWN) {
            return false;
        }
        let key = wp as u16;
        let alt = msg == WM_SYSKEYDOWN;
        if alt && !matches!(key, VK_DOWN | VK_UP) {
            return false;
        }
        if open && matches!(key, VK_ESCAPE | VK_TAB) {
            self.view.dropdown = None;
            self.dirty = true;
            return key != VK_TAB;
        }
        if (alt && matches!(key, VK_DOWN | VK_UP)) || matches!(key, VK_F4 | VK_RETURN | VK_SPACE) {
            if lp & (1 << 30) == 0 {
                let action = if open {
                    Action::MonitorAt(self.view.viewer.monitor_focus)
                } else {
                    Action::Monitor
                };
                self.action(action);
            }
            return true;
        }
        if !open {
            let current = self.view.viewer.selected_monitor();
            self.view.viewer.monitor_highlight(current);
        }
        if self.view.viewer.monitor_move(key) {
            if !open {
                self.action(Action::MonitorAt(self.view.viewer.monitor_focus))
            }
            self.dirty = true;
            return true;
        }
        false
    }
    pub fn set_fullscreen(&mut self, enable: bool) {
        if enable == self.view.full || enable && self.view.page != Page::Screen {
            return;
        }
        unsafe {
            let target = self.hwnd;
            if enable {
                let mut placement = WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as _,
                    ..Default::default()
                };
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as _,
                    ..Default::default()
                };
                if GetWindowPlacement(target, &mut placement) == 0
                    || GetMonitorInfoW(
                        MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST),
                        &mut info,
                    ) == 0
                {
                    return;
                }
                self.full.placement = Some(placement);
                self.full.style = GetWindowLongPtrW(target, GWL_STYLE);
                let b = info.rcMonitor;
                self.view.full = true;
                SetWindowLongPtrW(
                    target,
                    GWL_STYLE,
                    (self.full.style & !(WS_OVERLAPPEDWINDOW as isize)) | WS_POPUP as isize,
                );
                SetWindowPos(
                    target,
                    null_mut(),
                    b.left,
                    b.top,
                    b.right - b.left,
                    b.bottom - b.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOZORDER,
                );
                self.full.reveal();
                SetTimer(target, 2, 16, None);
            } else {
                KillTimer(target, 2);
                self.view.full = false;
                self.view.viewer.bar = 0;
                self.view.viewer.bar_pixels = 0;
                SetWindowLongPtrW(target, GWL_STYLE, self.full.style);
                if let Some(restore) = self.full.placement.take() {
                    SetWindowPlacement(target, &restore);
                }
                SetWindowPos(
                    target,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOZORDER,
                );
                self.full = Default::default();
            }
        }
        self.view.dropdown = None;
        self.dirty = true;
    }
    pub fn full_timer(&mut self) {
        if !self.view.full {
            return;
        }
        let mut p = POINT::default();
        let inside = unsafe {
            GetCursorPos(&mut p) != 0
                && ScreenToClient(self.hwnd, &mut p) != 0
                && WindowFromPoint({
                    let mut screen = p;
                    ClientToScreen(self.hwnd, &mut screen);
                    screen
                }) == self.hwnd
        };
        let y = p.y * 96 / self.dpi as i32;
        if inside && y >= 0 && y < self.view.viewer.bar.max(3)
            || self.view.viewer.bar > 0
                && matches!(
                    self.view.focus,
                    Some(Action::Chat | Action::FullScreen | Action::End)
                )
        {
            self.full.reveal();
        }
        let pixels = self.full.update(full_height(self.dpi));
        if pixels != self.view.viewer.bar_pixels {
            self.view.viewer.bar_pixels = pixels;
            self.view.viewer.bar = (pixels * 96 + self.dpi as i32 - 1) / self.dpi as i32;
            self.dirty = true;
        }
    }
}

// Use physical rectangles for the WinForms FlowLayout and TableLayout rules.
// The navigation hit boxes and remote picture remain in app-wide logical units.
struct Surface {
    d: Canvas,
    scale: f32,
}
impl Surface {
    fn new(c: &Canvas) -> Self {
        Self {
            d: Canvas::new(c.dc, 96, c.colors),
            scale: c.dpi as f32 / 96.,
        }
    }
    fn px(&self, n: i32) -> i32 {
        (n as f32 * self.scale).round_ties_even() as i32
    }
    fn font(&self, points: f32) -> i32 {
        (points * self.scale * 96. / 72.).ceil() as i32
    }
    fn logical(&self, b: Rect) -> Rect {
        let d = |n: i32| (n as f32 / self.scale).round_ties_even() as i32;
        Rect(d(b.0), d(b.1), d(b.0 + b.2) - d(b.0), d(b.1 + b.3) - d(b.1))
    }
    fn padded_size(&self, text: &str, px: i32, bold: bool) -> (i32, i32) {
        let (w, h) = self.d.measure(text, px, bold, 0);
        // TextRenderer reserves overhang for a default Label and Button.
        (w + (h + 5) / 6 + (h + 3) / 4, h)
    }
    fn button_width(&self, label: &str, min: i32, header: bool) -> i32 {
        let text = self.padded_size(label, self.font(10.), false).0;
        self.px(min)
            .max(text + 12 + if header { 0 } else { 2 * self.px(12) })
    }
    fn button(&self, v: &mut View, b: Rect, a: Action, label: &str, enabled: bool, header: bool) {
        let c = &self.d;
        let p = c.colors;
        let mut hit = self.logical(b);
        if a == Action::Retry {
            // A narrow viewer may have a chat panel immediately to the right.
            let pane = v.viewer_area;
            hit.2 = hit.2.min(pane.0 + pane.2 - hit.0);
            hit.3 = hit.3.min(pane.1 + pane.3 - hit.1);
            if hit.2 <= 0 || hit.3 <= 0 {
                return;
            }
        }
        if enabled {
            v.areas.push((hit, a))
        } else {
            crate::accessibility::disabled(hit, a)
        }
        let hover = enabled && v.pointer == Some(a);
        let pressed = hover && v.pressed == Some(a);
        let danger = a == Action::End;
        let primary = a == Action::Retry;
        let bg = if !enabled {
            if p.dark { p.input } else { 0xeef2f5 }
        } else if primary {
            if pressed {
                0x005f66
            } else if hover {
                0x00a5b3
            } else {
                TEAL
            }
        } else if pressed {
            match (p.dark, danger) {
                (false, false) => 0x9d9d9d,
                (false, true) => 0xff3141,
                (true, false) => 0x171717,
                (true, true) => 0x191919,
            }
        } else if danger {
            if p.dark {
                if hover { 0x333333 } else { p.input }
            } else {
                0xfff0f1
            }
        } else if p.dark && hover {
            0x2d2d2d
        } else {
            p.surface
        };
        let fg = if !enabled {
            if p.dark { p.muted } else { 0x70869a }
        } else if primary {
            WHITE
        } else if danger {
            if p.dark || header { p.danger } else { 0xb83d49 }
        } else {
            p.text
        };
        let outline = if v.focus == Some(a) {
            0x087f83
        } else if p.dark || !danger {
            p.border
        } else if header {
            0xffcdd3
        } else {
            0xf2dbde
        };
        let saved = c.clip(b);
        if primary {
            c.fill(b, if p.dark { p.input } else { 0xd3d8dc });
        }
        Shape::new(c, b.0, b.1, 1., outline, self.scale).round(
            [0.75, 0.75, b.2 as f32 - 1.5, b.3 as f32 - 1.5],
            6. * self.scale,
            Some(bg),
            !primary || v.focus == Some(a),
        );
        let mut text = b.inset(if header { 4 } else { self.px(12) + 4 }, 0);
        let label_h = c.measure(label, self.font(10.), false, 0).1;
        text.1 += text.3 / 2 - label_h / 2;
        text.3 = label_h;
        c.text(text, label, self.font(10.), false, fg, CENTER);
        c.unclip(saved)
    }
    fn checkbox(
        &self,
        v: &mut View,
        b: Rect,
        action: Action,
        label: &str,
        checked: bool,
        enabled: bool,
    ) {
        let c = &self.d;
        let k = self.scale;
        let p = c.colors;
        let bounds = self.logical(b);
        if enabled {
            v.areas.push((bounds, action))
        } else {
            crate::accessibility::disabled(bounds, action)
        }
        let saved = c.clip(b);
        let top = (b.3 as f32 - 15. * k) / 2.;
        let fill = match (checked, p.dark) {
            (true, true) => TEAL,
            (true, false) => 0x0063ff,
            (false, true) => p.input,
            (false, false) => 0xfafbfc,
        };
        let line = if checked {
            0x0063ff
        } else if p.dark {
            p.border
        } else {
            0x999ea5
        };
        Shape::new(c, b.0, b.1, 1., line, k).round(
            [k / 2., top, 14. * k, 14. * k],
            2. * k,
            Some(fill),
            true,
        );
        if checked {
            Shape::new(c, b.0, b.1, 1., WHITE, k * 1.3)
                .miter()
                .polyline(&[
                    (3.5 * k, top + 7.5 * k),
                    (6.3 * k, top + 10. * k),
                    (11. * k, top + 4.5 * k),
                ]);
        }
        let offset = (23. * k) as i32;
        c.text(
            Rect(b.0 + offset, b.1, b.2 - offset, b.3),
            label,
            self.font(10.5),
            false,
            if p.dark { p.text } else { 0x1e3150 },
            DT_SINGLELINE | DT_VCENTER,
        );
        c.unclip(saved);
    }
}
const MONITOR_ROWS: usize = 8;
const FULL_BUTTONS: [(Action, &str, i32); 3] = [
    (Action::Chat, "ChatGPT", 96),
    (Action::FullScreen, "ExitFullScreen", 190),
    (Action::End, "EndSupport", 160),
];
fn full_height(dpi: u32) -> i32 {
    let px = |n: i32| (n as f32 * dpi as f32 / 96.).round_ties_even() as i32;
    px(38) + 2 * (px(3) + px(4))
}

impl View {
    fn stream_label(&self) -> String {
        let metrics = &self.status.subtitle;
        if metrics.is_empty() {
            return self
                .text(if self.viewer.retry {
                    "ConnectionScreenInterrupted"
                } else {
                    "WaitingFreshFrame"
                })
                .into();
        }
        match self.status.route.as_str() {
            "" => metrics.clone(),
            route => format!("{route} · {metrics}"),
        }
    }
    fn input_label(&self) -> std::borrow::Cow<'_, str> {
        if self.status.connected
            && self.viewer.sign_in
            && (!self.viewer.input_allowed
                || self.viewer.view_only
                || !self.viewer.prefs.control
                || self.status.preview)
        {
            return format!("{} · {}", self.text("ViewOnly"), self.text("WindowsSignIn")).into();
        }
        let message = if !self.status.connected {
            self.text("ConnectToControl")
        } else if self.status.preview || !self.viewer.prefs.control || self.viewer.view_only {
            self.text("ViewOnly")
        } else if self.status.connecting || self.status.reconnecting {
            self.text("ControlAwaitingConnection")
        } else if self.status.streaming && !self.viewer.input_allowed {
            self.text("ViewOnly")
        } else if !self.viewer.notice.is_empty() {
            &self.viewer.notice
        } else if !self.status.streaming {
            self.text("WaitingFreshFrame")
        } else if self.viewer.sign_in {
            self.text("WindowsSignIn")
        } else {
            ""
        };
        message.into()
    }
    // Both the windowed footer and full-screen toolbar embed the route
    // indicator between the device prefix and the live stream statistics.
    fn route_label(&self, c: &Canvas, b: Rect, full: bool) {
        let d = Canvas::new(c.dc, 96, c.colors);
        let color = c.colors.muted;
        let px = ((if full { 10.5 } else { 9.5 }) * c.dpi as f32 / 72.).ceil() as i32;
        let value = self.stream_label();
        let mut r = b;
        let saved = d.clip(r);
        let align = DT_SINGLELINE | DT_VCENTER;
        if full {
            let prefix = if self.viewer.sign_in {
                format!("{} · {} · ", self.input_label(), self.status.remote)
            } else {
                format!("{} · ", self.status.remote)
            };
            d.text(r, &prefix, px, false, color, align);
            let delta = d.measure(&prefix, px, false, 0).0;
            r.0 += delta;
            r.2 -= delta;
        }
        let dot = if value.starts_with("Relay · ") {
            Some(0xf59e0b)
        } else if value.starts_with("Direct LAN · ") || value.starts_with("Direct WAN · ") {
            Some(0x22c55e)
        } else {
            None
        };
        if let Some(fill) = dot {
            let diameter = c.scale(8);
            let delta = diameter + c.scale(7);
            d.dot(
                Rect(r.0, r.1 + (r.3 - diameter) / 2, diameter, diameter),
                fill,
            );
            r.0 += delta;
            r.2 -= delta;
        }
        d.text(r, &value, px, false, color, align);
        d.unclip(saved)
    }
    pub fn viewer_footer(&self, c: &Canvas, w: i32, h: i32) {
        let left = c.scale(218) + c.scale(24);
        let width = (c.scale(w) - left - c.scale(24)).max(0);
        let stream = (width as f32 * 0.58) as i32;
        let y = c.scale(h - 48);
        let height = c.scale(h) - y;
        self.route_label(c, Rect(left, y, stream, height), false);
        let d = Canvas::new(c.dc, 96, c.colors);
        let px = (9.5 * c.dpi as f32 / 72.).ceil() as i32;
        let line = d.measure("CPU", px, false, 0).1;
        let label = self.input_label();
        let mut b = Rect(
            left + stream + (line + 5) / 6,
            y,
            width - stream - (line + 3) / 4 - (line + 5) / 6,
            height,
        );
        let wrapped = d.measure(&label, px, false, b.2).1;
        b.1 += b.3 / 2 - wrapped / 2;
        b.3 = wrapped;
        // The label reserves side bearings but clips only at the column edge,
        // so an italic or antialiased glyph can occupy the overhang.
        let clip = d.clip(Rect(left + stream, y, width - stream, height));
        d.text(
            b,
            &label,
            px,
            false,
            c.colors.muted,
            DT_RIGHT | DT_WORDBREAK | DT_NOCLIP,
        );
        d.unclip(clip);
    }
    pub fn live_badge(&self, c: &Canvas, b: Rect) {
        let text = format!("●  {}", self.text("Live"));
        let d = Canvas::new(c.dc, 96, c.colors);
        let px = (8.5 * c.dpi as f32 / 72.).ceil() as i32;
        let (w, h) = d.measure(&text, px, true, 0);
        let side = (h + 5) / 6;
        let left = c.scale(b.0) + c.scale(16);
        let top = c.scale(b.1) + c.scale(14);
        let badge = Rect(
            left,
            top,
            w + side + (h + 3) / 4 + c.scale(8) * 2,
            h + c.scale(5) * 2,
        );
        let clip = c.clip(b);
        d.fill(
            badge,
            if c.colors.dark {
                c.colors.input
            } else {
                0xe3f3e9
            },
        );
        d.text(
            Rect(left + c.scale(8) + side, top + c.scale(5), w, h),
            &text,
            px,
            true,
            if c.colors.dark { TEAL } else { 0x206b45 },
            DT_SINGLELINE,
        );
        c.unclip(clip);
    }
    pub fn session_header(&mut self, c: &Canvas, w: i32, heading: &'static str) {
        let s = Surface::new(c);
        let d = &s.d;
        let p = c.colors;
        let px = |n| s.px(n);
        let origin = px(218);
        let below = px(w) - origin < px(1040);
        let center = px(if below { 52 } else { 66 });
        let title = self.text(heading);
        let (title_w, title_h) = d.measure(title, s.font(19.5), true, 0);
        let title_width = px(241).max(title_w + px(58));
        let end = self.text("EndSupport");
        let end_width = s.button_width(end, 104, true);
        let end_left = px(w) - px(18) - end_width;
        let reconnecting = self.status.connecting || self.status.reconnecting;
        let status = self.text(if reconnecting {
            "Reconnecting"
        } else {
            "Connected"
        });
        let status_size = s.padded_size(status, s.font(9.5), false);
        let pill_width = px(106).max(status_size.0 + px(32));
        let pill_left = end_left - px(11) - pill_width;
        s.button(
            self,
            Rect(end_left, center - px(19), end_width, px(38)),
            Action::End,
            end,
            !self.status.ending,
            true,
        );
        let pill = Rect(pill_left, center - px(17), pill_width, px(34));
        let fill = if p.dark {
            p.input
        } else if reconnecting {
            0xfff4de
        } else {
            0xe3f3e9
        };
        let radius = (pill.3 - 1) as f32 / 2.;
        Shape::new(d, pill.0, pill.1, 1., fill, 1.).round(
            [0., 0., (pill.2 - 1) as f32, (pill.3 - 1) as f32],
            radius,
            Some(fill),
            false,
        );
        let warning = if p.dark { 0xe7bc6a } else { 0x8b5e12 };
        let ink = if reconnecting {
            warning
        } else if p.dark {
            TEAL
        } else {
            0x206b45
        };
        let dot_color = if reconnecting || p.dark {
            ink
        } else {
            0x32895b
        };
        let clip = d.clip(pill);
        for (text, size, inset, color) in [
            ("●", s.font(9.), 12, dot_color),
            (status, s.font(9.5), 30, ink),
        ] {
            let (width, height) = d.measure(text, size, false, 0);
            let r = Rect(
                pill.0 + px(inset) + (height + 5) / 6,
                pill.1 + (pill.3 - height) / 2,
                width,
                height,
            );
            d.text(r, text, size, false, color, DT_SINGLELINE);
        }
        d.unclip(clip);
        let left = origin + px(18);
        let title_top = center - px(28);
        d.text(
            Rect(left, title_top, title_w, title_h),
            title,
            s.font(19.5),
            true,
            if p.dark { p.text } else { 0x0f2340 },
            DT_SINGLELINE,
        );
        let subtitle_top = (center + px(8)).max(title_top + title_h + px(2));
        d.text(
            Rect(left, subtitle_top, title_width - px(18), px(24)),
            &self.status.remote,
            s.font(11.),
            false,
            if p.dark { p.muted } else { 0x8f9ca9 },
            DT_SINGLELINE,
        );
        d.fill(Rect(origin, px(18), px(w) - origin, 1), p.border);
        let chart_left = if below { left } else { origin + title_width };
        let chart_right = if below {
            px(w) - px(18)
        } else {
            pill_left - px(10)
        };
        let bounds = Rect(
            chart_left,
            px(if below { 96 } else { 34 }),
            (chart_right - chart_left).max(0),
            px(66),
        );
        self.viewer.chart_bounds = s.logical(bounds);
        self.viewer.charts.draw_pixels(c, bounds, self);
    }

    pub(super) fn monitor_label(&self, n: usize) -> String {
        if self
            .viewer
            .monitors
            .get(n)
            .is_none_or(|&(_, primary)| primary)
        {
            self.text("PrimaryMonitor").into()
        } else {
            self.text("MonitorNumber")
                .replace("{0}", &(n + 1).to_string())
        }
    }
    fn can_ask(&self) -> bool {
        self.chat.open
            || self.status.streaming
                && (self.viewer.tools || self.viewer.phone && !self.viewer.sign_in)
    }
    pub(super) fn economy_enabled(&self) -> bool {
        self.status.connected
            && !self.status.ending
            && !self.viewer.retry
            && self.status.route == "Relay"
    }
    pub fn screen(&mut self, c: &Canvas, w: i32, h: i32) {
        let s = Surface::new(c);
        let p = c.colors;
        let d = &s.d;
        let px = |n| s.px(n);
        let left = px(218);
        let top = px(self.viewer.header);
        let width = px(w) - left;
        let font = s.font(10.5);
        let monitor = self.text("Monitor");
        let secure = if self.viewer.phone {
            "Phone controls"
        } else {
            "Ctrl+Alt+Del"
        };
        let keys = [
            (
                "MouseKeyboardControl",
                Action::Input,
                self.viewer.input_allowed && self.viewer.prefs.control,
                self.viewer.input_allowed && !self.viewer.view_only,
            ),
            (
                "ShareClipboard",
                Action::Clipboard,
                self.viewer.prefs.clipboard,
                !self.viewer.view_only && self.viewer.clipboard,
            ),
            (
                "RelayEconomy",
                Action::Economy,
                self.economy_enabled() && self.viewer.prefs.relay_economy,
                self.economy_enabled(),
            ),
        ];
        let buttons = [
            (
                Action::Chat,
                "ChatGPT",
                s.button_width("ChatGPT", 96, false),
                self.can_ask(),
            ),
            (
                Action::Attention,
                secure,
                s.button_width(secure, 116, false),
                !self.viewer.view_only
                    && !self.viewer.sign_in
                    && !self.chat.open
                    && self.viewer.input_allowed
                    && self.status.streaming
                    && self.viewer.prefs.control,
            ),
            (
                Action::FullScreen,
                self.text("FullScreen"),
                s.button_width(self.text("FullScreen"), 124, false),
                self.status.streaming,
            ),
        ];
        let buttons_w = buttons.iter().map(|b| b.2).sum::<i32>();
        let mut controls = [Rect::default(); 5];
        (controls[0].2, controls[0].3) = d.measure(monitor, font, false, 0);
        controls[1] = Rect(0, 0, px(139), px(24) + 6);
        for (i, key) in keys.iter().enumerate() {
            let (w, h) = d.measure(self.text(key.0), font, false, 0);
            controls[i + 2] = Rect(0, 0, w + px(23), h.max(px(20)));
        }
        let margins = [14, 24, 24, 26, 0].map(px);
        let wanted = controls.iter().map(|r| r.2).sum::<i32>() + margins.iter().sum::<i32>();
        let inset = (width - px(18) - wanted - buttons_w - px(16)).clamp(px(18), px(146));
        let button_left = left + width - inset - buttons_w - 2 * px(8);
        let origin = left + px(18);
        let mut row_top = top + px(8);
        let mut first = 0;
        while first < controls.len() {
            let mut cursor = origin;
            let mut next = first;
            let mut height = 0;
            while next < controls.len() {
                let item = &mut controls[next];
                let end = cursor + item.2 + margins[next];
                if next > first && end > button_left {
                    break;
                }
                item.0 = cursor;
                cursor = end;
                height = height.max(item.3);
                next += 1;
            }
            for b in &mut controls[first..next] {
                b.1 = row_top + (height - b.3) / 2;
            }
            row_top += height;
            first = next;
        }
        let height = (row_top - top + px(8)).max(px(52)).max(px(38) + px(8) * 2);
        d.fill(
            Rect(left, top, width, height),
            if p.dark { p.input } else { 0xf7f9fb },
        );
        d.text(
            controls[0],
            monitor,
            font,
            false,
            if p.dark { p.muted } else { 0x5b6979 },
            DT_SINGLELINE,
        );
        let b = controls[1];
        self.viewer.selection = s.logical(b);
        let focused = self.focus == Some(Action::Monitor) || self.dropdown == Some(Action::Monitor);
        let name = self.monitor_label(self.viewer.selected_monitor());
        crate::settings::combo(
            d,
            b,
            s.scale,
            focused,
            &name,
            font,
            if p.dark { p.text } else { 0x1e3150 },
        );
        self.areas.push((self.viewer.selection, Action::Monitor));
        for (i, (key, action, on, enabled)) in keys.into_iter().enumerate() {
            s.checkbox(self, controls[i + 2], action, self.text(key), on, enabled);
        }
        let mut x = button_left;
        for (action, name, bw, enabled) in buttons {
            let bounds = Rect(x, top + (height - px(38)) / 2, bw, px(38));
            if action == Action::Attention {
                self.viewer.attention = s.logical(bounds)
            }
            s.button(self, bounds, action, name, enabled, false);
            x += bw + px(8);
        }
        let screen_top = s.logical(Rect(0, top + height, 0, 0)).1;
        self.viewer_area = self.split_chat(
            c,
            Rect(218, screen_top, w - 218, (h - screen_top - 48).max(0)),
        );
        c.fill(self.viewer_area, 0);
    }
    fn monitor_menu(&mut self, c: &Canvas) {
        let s = Surface::new(c);
        let d = &s.d;
        let px = |n| s.px(n);
        let b = self.viewer.selection.scaled(c.dpi);
        let height = px(24).max(1);
        let count = self.viewer.monitors.len().max(1);
        let usable = px(self.viewer_area.1 + self.viewer_area.3) - b.bottom;
        let rows = count
            .min(MONITOR_ROWS)
            .min((usable / height).max(1) as usize);
        self.viewer.monitor_rows = rows;
        self.viewer.monitor_highlight(self.viewer.monitor_focus);
        let brush = |color| rgb(unsafe { GetSysColor(color) });
        let menu = Rect(b.left, b.bottom, b.right - b.left, rows as i32 * height + 2);
        d.fill(menu, brush(COLOR_WINDOWFRAME));
        let font = s.font(10.5);
        let indent = (d.measure("CPU", font, false, 0).1 + 5) / 6;
        for i in 0..rows {
            let index = self.viewer.monitor_top + i;
            let r = Rect(
                menu.0 + 1,
                menu.1 + 1 + i as i32 * height,
                menu.2 - 2,
                height,
            );
            let current = index == self.viewer.monitor_focus;
            d.fill(
                r,
                brush(if current {
                    COLOR_HIGHLIGHT
                } else {
                    COLOR_WINDOW
                }),
            );
            d.text(
                r.inset(indent, 0),
                &self.monitor_label(index),
                font,
                false,
                brush(if current {
                    COLOR_HIGHLIGHTTEXT
                } else {
                    COLOR_WINDOWTEXT
                }),
                LEFT,
            );
            self.areas.push((s.logical(r), Action::MonitorAt(index)));
        }
        if rows < count {
            let rail = Rect(menu.0 + menu.2 - 1 - px(4), menu.1 + 1, px(4), menu.3 - 2);
            let thumb = (rail.3 * rows as i32 / count as i32).max(px(6));
            let offset = (rail.3 - thumb) * self.viewer.monitor_top as i32 / (count - rows) as i32;
            d.fill(rail, brush(COLOR_SCROLLBAR));
            d.fill(
                Rect(rail.0, rail.1 + offset, rail.2, thumb),
                brush(COLOR_GRAYTEXT),
            );
        }
    }
    fn full_toolbar(&mut self, c: &Canvas) {
        let s = Surface::new(c);
        let px = |n| s.px(n);
        let width = px(self.viewer.client_width);
        let height = full_height(c.dpi);
        let y = self.viewer.bar_pixels - height;
        s.d.fill(Rect(0, y, width, height), c.colors.canvas);
        let mut right = width - px(8);
        let margin = px(3);
        let mut rectangles = [Rect::default(); 3];
        for (i, &(_, key, min)) in FULL_BUTTONS.iter().enumerate().rev() {
            let w = s.button_width(self.text(key), min, false);
            right -= margin + w;
            rectangles[i] = Rect(right, y + (height - px(38)) / 2, w, px(38));
            right -= margin;
        }
        let chart = Rect(
            right - px(12) - px(264),
            y + (height - px(34)) / 2,
            px(264),
            px(34),
        );
        let first = px(16) + margin;
        self.route_label(
            c,
            Rect(
                first,
                y + px(4),
                chart.0 - px(12) - margin - first,
                height - px(4) * 2,
            ),
            true,
        );
        self.viewer.chart_bounds = s.logical(chart);
        self.viewer.charts.draw_pixels(c, chart, self);
        for (r, (action, key, _)) in rectangles.into_iter().zip(FULL_BUTTONS) {
            let enabled = match action {
                Action::Chat => self.can_ask(),
                Action::End => !self.status.ending,
                _ => true,
            };
            s.button(self, r, action, self.text(key), enabled, false);
        }
    }
    fn interruption(&mut self, c: &Canvas, key: &'static str, retry: bool) {
        let s = Surface::new(c);
        let d = &s.d;
        let b = self.viewer_area.scaled(c.dpi);
        let px = |n| s.px(n);
        let label = self.text(key);
        let font = s.font(10.5);
        let (width, height) = s.padded_size(label, font, false);
        let label_h = height + 2 * px(7);
        let label_w = width + 2 * px(10);
        let total = label_h + if retry { px(8) + px(38) } else { 0 };
        let center = |w: i32| b.left + ((b.right - b.left - w) / 2).max(0);
        let top = b.top + ((b.bottom - b.top - total) / 2).max(0);
        let clip = d.clip(Rect(b.left, b.top, b.right - b.left, b.bottom - b.top));
        // The translucent WinForms Label blends onto screenSurface's color.
        d.fill(
            Rect(center(label_w), top, label_w, label_h),
            if c.colors.dark { 0x1a272f } else { 0x45535c },
        );
        d.text(
            Rect(
                center(label_w) + px(10) + (height + 5) / 6,
                top + px(7),
                width,
                height,
            ),
            label,
            font,
            false,
            WHITE,
            LEFT,
        );
        if retry {
            let caption = self.text("ConnectionRetryStream");
            let width = px(160).max(s.padded_size(caption, s.font(10.), false).0 + 2 * px(12) + 10);
            s.button(
                self,
                Rect(center(width), top + label_h + px(8), width, px(38)),
                Action::Retry,
                caption,
                true,
                false,
            );
        }
        d.unclip(clip);
    }
    pub fn viewer_overlays(&mut self, c: &Canvas) {
        if self.page != Page::Screen || self.modal {
            return;
        }
        if self.status.connected && !self.status.ending && !self.status.preview {
            if self.viewer.retry && !self.status.reconnecting {
                self.interruption(c, "ConnectionScreenInterrupted", true);
            } else if let Some(key) = self.viewer.warning.label() {
                self.interruption(c, key, false);
            } else if self.viewer.desktop_paused && !self.status.reconnecting {
                self.interruption(c, "WaitingForUserDesktop", false);
            } else if let Some(message) = self.viewer.waiting_for_desktop
                && !self.status.streaming
                && !self.status.reconnecting
            {
                self.interruption(c, message, false);
            }
        }
        if self.dropdown == Some(Action::Monitor) && !self.full {
            self.monitor_menu(c)
        }
        if self.full && self.viewer.bar_pixels > 0 {
            self.full_toolbar(c)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{accessibility::tests::test_view, charts::tests::raster, preferences::Language};
    #[test]
    fn reconnect_warning_waits_two_seconds_across_attempts_and_clears_on_recovery() {
        let mut warning = ReconnectWarning::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        assert!(!warning.tick(now));
        warning.interrupt(now, false);
        warning.interrupt(at(1500), true);
        assert!(!warning.tick(at(1999)));
        assert_eq!(warning.label(), None);
        assert!(warning.tick(at(2000)));
        assert_eq!(warning.label(), Some("SessionRetrying"));
        warning.recover();
        assert!(!warning.tick(at(5000)));
        assert_eq!(warning.label(), None);
    }

    #[test]
    fn only_a_failed_stream_shows_the_sized_resume_action() {
        let _drawing = Drawing::start().unwrap();
        let mut v = test_view();
        v.page = Page::Screen;
        v.status.connected = true;
        v.viewer_area = Rect(0, 0, 464, 135);
        v.areas.clear();
        let initial = raster(464, 135, 96, false, |c| v.viewer_overlays(c));
        assert!(initial.iter().all(|&pixel| pixel == 0));
        assert!(v.areas.is_empty());
        v.viewer.desktop_paused = true;
        let paused = raster(464, 135, 96, false, |c| v.viewer_overlays(c));
        assert!(paused.iter().any(|&pixel| pixel != 0));
        assert!(v.areas.is_empty());
        v.viewer.desktop_paused = false;
        v.viewer.waiting_for_desktop = Some("WaitingForUserDesktop");
        assert_eq!(
            raster(464, 135, 96, false, |c| v.viewer_overlays(c)),
            paused
        );
        v.viewer.waiting_for_desktop = Some("WaitingForLockScreen");
        let waiting = raster(464, 135, 96, false, |c| v.viewer_overlays(c));
        assert_ne!(waiting, initial);
        assert!(v.areas.is_empty());
        v.status.streaming = true;
        assert_eq!(
            raster(464, 135, 96, false, |c| v.viewer_overlays(c)),
            initial
        );
        v.status.streaming = false;
        v.viewer.waiting_for_desktop = None;
        v.viewer.retry = true;
        v.language = Language::French;
        let retry = raster(464, 135, 96, false, |c| v.viewer_overlays(c));
        assert!(retry.contains(&TEAL));
        assert_eq!(v.areas, [(Rect(147, 69, 170, 38), Action::Retry)]);
        v.areas.clear();
        v.viewer_area.2 = 120;
        raster(464, 135, 96, false, |c| v.viewer_overlays(c));
        assert_eq!(v.hit(120, 84), None);
    }

    #[test]
    fn monitor_keyboard_reaches_last_and_keeps_cancellation_local() {
        let mut v = Viewer {
            monitor: 5,
            monitors: (0..24).map(|id| (id, id == 5)).collect(),
            monitor_rows: 8,
            ..Default::default()
        };
        v.monitor_highlight(v.selected_monitor());
        for key in [VK_DOWN, VK_DOWN, VK_NEXT, VK_NEXT, VK_END] {
            assert!(v.monitor_move(key));
        }
        assert_eq!((v.monitor_top, v.monitor_focus, v.monitor), (16, 23, 5));
        assert!(v.monitor_move(VK_PRIOR));
        assert_eq!(v.monitor_focus, 16);
        assert!(v.monitor_move(VK_UP));
        assert_eq!(v.monitor_top, 15);
        assert!(v.monitor_move(VK_HOME));
        assert_eq!(v.monitor_focus, 0);
        v.monitor_highlight(v.selected_monitor());
        assert_eq!(v.monitor_focus, 5);
    }
    #[test]
    fn sign_in_control_requires_permission_and_respects_the_view_only_preference() {
        let _drawing = Drawing::start().unwrap();
        let mut v = test_view();
        v.page = Page::Screen;
        v.status.connected = true;
        v.status.streaming = true;
        v.viewer.prefs.control = true;
        v.viewer.tools = false;
        for language in [Language::English, Language::French, Language::Spanish] {
            v.language = language;
            v.viewer.sign_in = true;
            v.viewer.input_allowed = false;
            v.viewer.notice = v.text("RestoringControl").into();
            assert_eq!(
                v.input_label(),
                format!("{} · {}", v.text("ViewOnly"), v.text("WindowsSignIn"))
            );
            v.areas.clear();
            raster(1280, 130, 96, false, |c| v.screen(c, 1280, 860));
            assert!(!v.areas.iter().any(|a| a.1 == Action::Input));
            assert!(!v.areas.iter().any(|a| a.1 == Action::Attention));
            assert!(v.viewer.prefs.control);
            v.viewer.input_allowed = true;
            v.viewer.notice.clear();
            assert_eq!(v.input_label(), v.text("WindowsSignIn"));
            v.viewer.view_only = true;
            assert_eq!(
                v.input_label(),
                format!("{} · {}", v.text("ViewOnly"), v.text("WindowsSignIn"))
            );
            v.viewer.view_only = false;
            v.viewer.input_allowed = false;
            v.viewer.sign_in = false;
            v.viewer.notice.clear();
            assert_eq!(v.input_label(), v.text("ViewOnly"));
            v.viewer.input_allowed = true;
            assert_eq!(v.input_label(), "");
            v.areas.clear();
            raster(1280, 130, 96, false, |c| v.screen(c, 1280, 860));
            assert!(v.areas.iter().any(|a| a.1 == Action::Input));
            assert!(v.areas.iter().any(|a| a.1 == Action::Attention));
        }
    }

    #[test]
    fn original_viewer_layout_scales_without_clipping_or_covering_the_chat_edge() {
        let _drawing = Drawing::start().unwrap();
        for dpi in [96u32, 120, 144] {
            let px = |n: i32| (n as f32 * dpi as f32 / 96.).round_ties_even() as i32;
            for dark in [false, true] {
                for w in [1600, 1280, 1024] {
                    let mut v = test_view();
                    v.language = match dpi {
                        96 => Language::English,
                        120 => Language::French,
                        _ => Language::Spanish,
                    };
                    v.page = Page::Screen;
                    v.focus = None;
                    v.areas.clear();
                    v.viewer.client_width = w;
                    v.viewer.tools = true;
                    v.viewer.clipboard = true;
                    v.viewer.input_allowed = true;
                    v.status.connected = true;
                    v.status.preview = true;
                    assert_eq!(v.input_label(), v.text("ViewOnly"));
                    v.status.preview = false;
                    v.status.streaming = true;
                    v.status.remote = "TEST PC".into();
                    v.status.route = "Direct LAN".into();
                    v.status.subtitle = "H.264 · 18.0 fps · 1.8 Mbit/s · capture 12 ms".into();
                    let width = px(w);
                    let toolbar = raster(width, px(130), dpi, dark, |c| v.screen(c, w, 860));
                    assert_eq!(
                        toolbar[px(219) as usize],
                        if dark { 0x2b2b2b } else { 0xf7f9fb }
                    );
                    assert_eq!(
                        v.areas
                            .iter()
                            .map(|(_, action)| *action)
                            .collect::<Vec<_>>(),
                        [
                            Action::Monitor,
                            Action::Input,
                            Action::Clipboard,
                            Action::Chat,
                            Action::Attention,
                            Action::FullScreen
                        ]
                    );
                    assert_eq!(
                        v.hit(v.viewer.selection.0 + 4, v.viewer.selection.1 + 4),
                        Some(Action::Monitor)
                    );
                    for (rect, _) in &v.areas {
                        assert!(
                            rect.0 >= 218
                                && rect.0 + rect.2 <= w
                                && rect.1 + rect.3 <= v.viewer_area.1
                        )
                    }
                    let header_height = px(if w - 218 < 1040 { 174 } else { 116 });
                    v.areas.clear();
                    let header = raster(width, header_height, dpi, dark, |c| {
                        let d = Canvas::new(c.dc, 96, c.colors);
                        d.fill(Rect(0, 0, width, header_height), c.colors.surface);
                        d.fill(Rect(0, header_height - 1, width, 1), c.colors.border);
                        v.session_header(c, w, "RemoteScreen");
                    });
                    assert_eq!(v.areas.last().unwrap().1, Action::End);
                    assert!(v.viewer.chart_bounds.2 > 0);
                    assert_eq!(
                        header[(px(18) * width + px(218)) as usize],
                        Palette::new(dark).border
                    );
                    v.viewer.view_only = true;
                    let footer = raster(width, px(48), dpi, dark, |c| {
                        c.fill(Rect(0, 0, w, 48), c.colors.surface);
                        v.viewer_footer(c, w, 48)
                    });
                    assert!(footer.contains(&0x22c55e));
                    v.viewer.view_only = false;

                    if w != 1600 {
                        continue;
                    }
                    v.full = true;
                    v.areas.clear();
                    v.viewer_area = Rect(0, 0, w - 350, 860);
                    v.viewer.bar_pixels = full_height(dpi);
                    let full = raster(width, v.viewer.bar_pixels, dpi, dark, |c| {
                        v.viewer_overlays(c)
                    });
                    assert_eq!(full[(width - 1) as usize], Palette::new(dark).canvas);
                    assert_eq!(v.areas.len(), 3);
                    assert_eq!(v.viewer.chart_bounds.2, 264);
                    assert!(v.areas.last().unwrap().0.0 > w - 350);
                    let badge = raster(px(240), px(60), dpi, dark, |c| {
                        v.live_badge(c, Rect(0, 0, w, 860))
                    });
                    assert_eq!(
                        badge[(px(240) * px(14) + px(16)) as usize],
                        if dark { 0x2b2b2b } else { 0xe3f3e9 }
                    );
                }
            }
        }
    }
}
