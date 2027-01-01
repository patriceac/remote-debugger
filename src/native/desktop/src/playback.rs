//! One stream per foreground viewer. Decode every dependency on the transport
//! thread. Swap a single owned picture into the UI, never a queue of bitmaps.
use crate::{App, Event, draw::*, model::*};
use rd_controller::{Geometry, Session, StreamOptions};
use rd_local_api::desktop_state::bound_to_default;
use rd_video::{Cursor, Decoder, Frame};
use serde_json::Value;
use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW, WM_APP};

#[path = "handoff.rs"]
mod handoff;
use handoff::{Handoff, Preview, Sample};

pub const WAKE: u32 = WM_APP + 10;

fn recovery_deadline(result: &io::Result<()>, now: Instant) -> Option<Instant> {
    result
        .as_ref()
        .is_err_and(rd_controller::recoverable_stream_error)
        .then(|| now + Duration::from_millis(500))
}

// Older peers can omit generation zero. An explicit transition, disconnect
// or malformed field must still invalidate the previous picture.
pub(super) fn ready_desktop(report: &Value) -> Option<(i64, bool)> {
    let generation = report
        .get("desktopGeneration")
        .map_or(Some(0), Value::as_i64)?;
    let ready = report
        .get("desktopReady")
        .map_or(Some(generation == 0), Value::as_bool)?;
    let signed_out = report
        .get("signedOut")
        .map_or(Some(false), Value::as_bool)?;
    (report["session"]["connected"] == true && generation >= 0 && ready)
        .then_some((generation, signed_out))
}

#[derive(Default)]
struct StreamMeter {
    started: Option<Instant>,
    refreshed: Option<Instant>,
    frames: u64,
    bytes: u64,
    text: String,
}
impl StreamMeter {
    // Count only frames the UI accepts. Socket renewal during the same live
    // stream keeps these totals. Unchanged-screen reports never contribute.
    fn sample(&mut self, bytes: u64, now: Instant) -> Option<(f64, f64)> {
        self.frames += 1;
        self.bytes += bytes;
        if self
            .refreshed
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(250))
        {
            return None;
        }
        self.refreshed = Some(now);
        let seconds = now
            .duration_since(*self.started.get_or_insert(now))
            .as_secs_f64()
            .max(0.001);
        Some((
            self.frames as f64 / seconds,
            self.bytes as f64 * 8. / seconds / 1_000_000.,
        ))
    }
    fn observe(&mut self, pic: &Picture, format: &str) {
        if pic.transition {
            self.text = "JPEG".into();
            self.refreshed = None;
            return;
        }
        if let Some((fps, mbps)) = self.sample(pic.bytes, Instant::now()) {
            self.text = format
                .replace("{0}", pic.codec)
                .replace("{1:F1}", &decimal(fps))
                .replace("{2:F1}", &decimal(mbps))
                .replace("{3:F0}", &format!("{:.0}", pic.encode_ms));
        }
    }
}
fn decimal(value: f64) -> String {
    use windows_sys::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SDECIMAL};
    static SEPARATOR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let separator = SEPARATOR.get_or_init(|| {
        let mut buf = [0u16; 8];
        let n = unsafe {
            GetLocaleInfoEx(
                std::ptr::null(),
                LOCALE_SDECIMAL,
                buf.as_mut_ptr(),
                buf.len() as i32,
            )
        };
        if n > 1 {
            String::from_utf16_lossy(&buf[..n as usize - 1])
        } else {
            ".".into()
        }
    });
    format!("{value:.1}").replace('.', separator)
}

#[derive(Clone)]
pub struct Picture {
    pub frame: Frame,
    pub input_target: Option<rd_controller::InputTarget>,
    pub received: Instant,
    pub captured_ms: i64,
    pub geometry: Geometry,
    pub generation: i64,
    pub signed_out: bool,
    pub transition: bool,
    pub sequence: i64,
    bytes: u64,
    encode_ms: f64,
    codec: &'static str,
}
impl Picture {
    fn visible_at(&self, last_seen: Option<Instant>, now: Instant) -> bool {
        if self.transition {
            now.duration_since(self.received) < Duration::from_millis(500)
        } else {
            last_seen.is_some_and(|at| {
                at >= self.received && now.duration_since(at) < Duration::from_secs(3)
            })
        }
    }
}
/// An unchanged desktop is reported by the authenticated stream at two-second
/// intervals. This renews availability but must never count as a new image.
pub struct Confirmation {
    received: Instant,
    desktop: i64,
    geometry: Geometry,
    signed_out: bool,
    input: Option<rd_controller::InputTarget>,
}
impl Confirmation {
    fn matches(&self, p: &Picture) -> bool {
        !p.transition
            && p.received <= self.received
            && p.generation == self.desktop
            && p.signed_out == self.signed_out
            && p.geometry == self.geometry
    }
}
/// Time the black canvas that is actually painted, including intervals much
/// shorter than a diagnostic poll. Startup and deliberate pauses are excluded.
#[derive(Default)]
struct Intervals {
    started: bool,
    since: Option<Instant>,
    count: u64,
    longest: Duration,
}
impl Intervals {
    fn observe(&mut self, present: bool, now: Instant) {
        if present {
            self.started = true;
            if let Some(start) = self.since.take() {
                self.longest = self.longest.max(now.duration_since(start));
            }
        } else if self.started && self.since.is_none() {
            self.since = Some(now);
            self.count += 1;
        }
    }

    fn maximum(&self, now: Instant) -> Duration {
        self.since.map_or(self.longest, |start| {
            self.longest.max(now.duration_since(start))
        })
    }
}
#[derive(Default)]
struct Continuity {
    black: Intervals,
    non_live: Intervals,
    last_preview: Option<Instant>,
    previews: u64,
}
impl Continuity {
    fn painted(&mut self, picture: bool, preview: Option<Instant>, now: Instant) {
        self.black.observe(picture, now);
        self.non_live.observe(picture && preview.is_none(), now);
        if picture && preview.is_some() && self.last_preview != preview {
            self.last_preview = preview;
            self.previews += 1;
        }
    }
}
enum DisplayChange {
    Clear,
    Paused,
    Live(Picture),
    Preview(Preview),
}
pub struct Playback {
    activity: crate::activity::Activity,
    pub session: Session,
    pending: Arc<Mutex<Option<DisplayChange>>>,
    preview: Option<Preview>,
    pub picture: Option<Picture>,
    pub stop: Arc<AtomicBool>,
    pub epoch: u64,
    pub cursor: Cursor,
    pub frame_count: u64,
    pub confirmations: u64,
    pub socket_recoveries: u64,
    pub(super) restart_deadline: Option<Instant>,
    continuity: Continuity,
    pub drawn: u64,
    pub last_drawn: Option<(u64, i64)>,
    pub presented: Option<Instant>,
    pub last_seen: Option<Instant>,
    pub monitor: i32,
    pub economy: bool,
    pub retry: bool,
    recover_at: Option<Instant>,
    resume_after_unlock: bool,
    meter: StreamMeter,
}
impl Playback {
    fn new(session: Session) -> Self {
        Self {
            activity: crate::activity::Activity::hold(),
            session,
            pending: Default::default(),
            preview: None,
            picture: None,
            stop: Arc::new(AtomicBool::new(true)),
            epoch: 0,
            cursor: Cursor::default(),
            frame_count: 0,
            confirmations: 0,
            socket_recoveries: 0,
            restart_deadline: None,
            continuity: Continuity::default(),
            drawn: 0,
            last_drawn: None,
            presented: None,
            last_seen: None,
            monitor: 0,
            economy: true,
            retry: false,
            recover_at: None,
            resume_after_unlock: false,
            meter: Default::default(),
        }
    }
    fn clear(&mut self) {
        self.preview = None;
        self.picture = None;
        self.last_drawn = None;
        self.presented = None;
        self.cursor = Cursor::default();
        self.last_seen = None;
        self.meter.refreshed = None;
        self.meter.text.clear();
    }
    pub fn continuity(&self) -> (u64, u128, u128, u64) {
        let now = Instant::now();
        (
            self.continuity.black.count,
            self.continuity.black.maximum(now).as_millis(),
            self.continuity.non_live.maximum(now).as_millis(),
            self.continuity.previews,
        )
    }
    fn pause(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.recover_at = None;
        self.resume_after_unlock = false;
        self.epoch = self.epoch.wrapping_add(1);
        self.pending = Default::default();
        self.clear()
    }
    pub fn fresh(&self) -> bool {
        self.picture.as_ref().is_some_and(|p| {
            !p.transition
                && p.visible_at(self.last_seen, Instant::now())
                && !self.session.reconnecting()
                && bound_to_default()
                && self
                    .session
                    .latest_heartbeat()
                    .is_ok_and(|v| ready_desktop(&v) == Some((p.generation, p.signed_out)))
        })
    }
    pub fn waiting_for_picture(&self) -> bool {
        self.resume_after_unlock
            || !self.stop.load(Ordering::Acquire)
                && self.picture.is_none()
                && self.preview.is_none()
                && self
                    .meter
                    .started
                    .is_some_and(|at| at.elapsed() >= Duration::from_secs(3))
    }
    fn preview_visible(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|p| p.visible(Instant::now(), false))
            && !self.stop.load(Ordering::Acquire)
            && !self.session.reconnecting()
            && bound_to_default()
            && self
                .session
                .latest_heartbeat()
                .is_ok_and(|v| v["session"]["connected"] == true)
    }
    fn next(&mut self, view: &mut View, notice: Option<Confirmation>) -> bool {
        let change = self.pending.lock().unwrap().take();
        let mut changed = change.is_some();
        if let Some(new) = change {
            view.viewer.desktop_paused = matches!(new, DisplayChange::Paused);
            match new {
                DisplayChange::Live(p) => {
                    self.preview = None;
                    if self.picture.as_ref().is_some_and(|old| {
                        old.generation != p.generation
                            || old.geometry != p.geometry
                            || p.signed_out != old.signed_out
                            || p.transition != old.transition
                    }) {
                        self.clear()
                    }
                    let g = &p.geometry;
                    self.cursor.set_geometry([g.x, g.y, g.width, g.height]);
                    self.last_seen = Some(p.received);
                    self.picture = Some(p);
                }
                DisplayChange::Preview(preview) => {
                    if preview.visible(Instant::now(), true) {
                        self.clear();
                        self.preview = Some(preview);
                        self.meter.text = "JPEG".into();
                    } else if self.preview.is_none() {
                        self.clear();
                    }
                }
                DisplayChange::Clear | DisplayChange::Paused => self.clear(),
            }
        }
        if self.preview.is_some() && !self.preview_visible() {
            self.clear();
            changed = true;
        }
        // Consume an on-time confirmation before expiring the image. Windows
        // can deliver its paint timer and a queued confirmation in either order.
        if let (Some(n), Some(p), Some(last)) = (notice, self.picture.as_mut(), self.last_seen)
            && n.matches(p)
            && last <= n.received
            && p.visible_at(Some(last), n.received)
        {
            p.input_target = n.input;
            self.last_seen = Some(n.received);
            self.confirmations += 1;
        }
        if let Some(p) = &self.picture {
            if !self.fresh() {
                self.clear();
                changed = true;
            } else if changed {
                self.frame_count += 1;
                self.meter.observe(p, view.text("StreamMetrics"));
            }
        }
        changed || self.cursor.visual_changed()
    }
}
impl Drop for Playback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
impl App {
    pub fn connect_selected(&mut self) {
        if self.isolated
            || self.installed_busy
            || self.view.status.connecting
            || self.playback.is_some()
            || self.view.status.ending
        {
            return;
        }
        if self.view.selected_updating() {
            if let Some(request) = self.local.connect.take() {
                request.fail(
                    "local_busy",
                    "The device is updating. Check local_status again.",
                );
            }
            return;
        }
        let Some(client) = self.controller.clone() else {
            return;
        };
        let current = self.peers.get(self.view.roster.selected);
        let peer = match current {
            Some(p) if !client.lan_only() || p.host == self.view.devices.lan_address() => p.clone(),
            _ if client.lan_only() => {
                let host = self.view.devices.lan_address().to_owned();
                rd_controller::Peer {
                    name: host.clone(),
                    host,
                    online: true,
                    ..Default::default()
                }
            }
            _ => return,
        };
        if self.local.loopback && (!client.lan_only() || peer.host != "127.0.0.1") {
            self.view.status.message = self.view.text("LocalOnly").into();
            return;
        }
        let code = if client.lan_only() {
            if self.local.connect.is_some()
                || self.minimized
                || self.local.hidden_since.is_some()
                || self.view.page != Page::Connection
                || unsafe { GetForegroundWindow() } != self.hwnd
            {
                if let Some(request) = self.local.connect.take() {
                    request.fail(
                        "access_denied",
                        "Enter the pairing code in the visible desktop.",
                    );
                }
                return;
            }
            Some(self.view.devices.take_lan_code())
        } else {
            None
        };
        let retry = !peer.online && self.local.connect.is_none();
        if retry
            && (self.minimized
                || self.local.hidden_since.is_some()
                || self.view.page != Page::Connection
                || unsafe { GetForegroundWindow() } != self.hwnd)
        {
            return;
        }
        let wait = retry && !client.lan_only() && peer.platform == "windows";
        self.begin_connection(client, peer, code, wait);
    }

    fn begin_connection(
        &mut self,
        mut client: rd_controller::Controller,
        peer: rd_controller::Peer,
        code: Option<String>,
        wait: bool,
    ) {
        self.local.list_generation = self.local.list_generation.wrapping_add(1);
        self.view.status.connecting = true;
        self.view.status.message = self.view.text("Connecting").to_owned();
        self.view.status.remote = Device::from(&peer).name;
        self.active_peer = Some(peer.clone());
        self.local.route_failures = Some(client.observe_route_failures());
        self.cancel_connect = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel_connect.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = if let Some(code) = code {
                client.connect_lan(&peer, &code, &cancel)
            } else if wait {
                client.connect_returning_pc(&peer, &cancel)
            } else if !peer.online {
                client.connect_selected(&peer, &cancel)
            } else {
                client.connect_cancelable(&peer, &cancel)
            };
            if let Err(mpsc_err) = tx.send(Event::Connected(result))
                && let Event::Connected(Ok(session)) = mpsc_err.0
            {
                let _ = session.end();
            }
        });
    }
    pub fn connected(&mut self, result: io::Result<Session>) {
        self.view.status.connecting = false;
        self.view.status.message.clear();
        match result {
            Err(e) => {
                if !self.cancel_connect.load(Ordering::Acquire) {
                    self.route_failures();
                    self.device_failure("synchronization_failed", &e);
                    self.view.status.message = e.to_string();
                }
                self.local.route_failures = None;
                self.active_peer = None;
                self.view.controller_finished();
                if self.closing {
                    self.finish_close();
                }
            }
            Ok(session) => {
                let cancelled = self.pairing_cancelled(session.peer());
                if self.view.lan_only {
                    self.view.status.remote = Device::from(session.peer()).name;
                    self.active_peer = Some(session.peer().clone());
                }
                self.view.status.connected = true;
                self.view.status.remote_id = self
                    .active_peer
                    .as_ref()
                    .map(|p| p.fingerprint.clone())
                    .unwrap_or_default();
                session.sync_display_route(false, &mut self.view.status.route);
                self.view.status.subtitle = self.view.text("ConnectingStream").into();
                let playback = Playback::new(session);
                self.view.status.sleep_suspended = playback.activity.prevents_sleep();
                self.playback = Some(playback);
                if cancelled || self.closing || self.cancel_connect.load(Ordering::Acquire) {
                    self.end_session();
                    return;
                }
                self.route_failures();
                self.view.set_page(Page::Screen);
                self.init_viewer();
                // A view-only trial must not publish the session to a second
                // CLI client. Its local video counters need no remote lease.
                if !self.view_only
                    && let Some(p) = &self.playback
                    && let Err(e) = p.session.save_connection()
                {
                    // A different, live application may already own the CLI file.
                    // Never overwrite that grant or interrupt its session.
                    self.view.status.message = e.to_string();
                }
                self.start_video();
            }
        }
    }
    pub fn start_video(&mut self) {
        self.start_video_socket(false);
    }
    pub(super) fn local_desktop_locked(&mut self) {
        if self
            .playback
            .as_ref()
            .is_some_and(|p| !p.stop.load(Ordering::Acquire) || p.recover_at.is_some())
        {
            self.wait_for_unlock();
        }
    }
    fn wait_for_unlock(&mut self) {
        // Invalidate queued frames, input and clipboard changes together.
        // A later minimize, page change or session end cancels this resume.
        self.pause_video();
        if let Some(p) = &mut self.playback {
            p.resume_after_unlock = true;
        }
        self.dirty = true;
    }
    fn start_video_socket(&mut self, recovering: bool) {
        if self.view.status.ending
            || self.closing
            || self.isolated
            || !self.view.status.connected
            || self.view.page != Page::Screen
            || self.minimized
            || self.local.hidden_since.is_some()
        {
            return;
        }
        let Some(p) = self.playback.as_mut() else {
            return;
        };
        if !bound_to_default() {
            self.wait_for_unlock();
            return;
        }
        let resume = p.resume_after_unlock;
        if resume
            && (!p.session.video_retry_ready()
                || !p
                    .session
                    .latest_heartbeat()
                    .is_ok_and(|v| matches!(ready_desktop(&v), Some((_, false))))
                || !crate::presence::active_user())
        {
            return;
        }
        p.pause();
        self.view.viewer.desktop_paused = false;
        self.view.status.preview = false;
        if recovering {
            p.socket_recoveries += 1;
        } else {
            self.view.viewer.warning.recover();
            p.continuity = Continuity::default();
            p.meter = StreamMeter {
                started: Some(Instant::now()),
                ..Default::default()
            };
        }
        p.retry = false;
        static NEXT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        p.epoch = NEXT_EPOCH.fetch_add(2, Ordering::Relaxed);
        p.stop = Arc::new(AtomicBool::new(false));
        let epoch = p.epoch;
        let pending = p.pending.clone();
        let stop = p.stop.clone();
        let session = p.session.clone();
        let tx = self.tx.clone();
        let hwnd = self.hwnd as usize;
        let monitor = p.monitor;
        let relay_economy = p.economy;
        thread::spawn(move || {
            let mut decoder = None;
            let mut handoff = Handoff::default();
            let publish = |value: DisplayChange| {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let wake = pending.lock().unwrap().replace(value).is_none();
                if wake {
                    unsafe {
                        PostMessageW(hwnd as _, WAKE, 0, 0);
                    }
                }
            };
            let repaint = Arc::new(AtomicBool::new(false));
            let options = StreamOptions {
                monitor,
                repaint: Some(repaint.clone()),
                h264: rd_video::h264_available(),
                relay_economy,
                // The existing owner checks a new heartbeat before opening
                // any replacement stream, including after a local unlock.
                recovering: recovering || resume,
                discover_routes: true,
                ..Default::default()
            };
            let result = session.stream(&options, &stop, |packet| {
                if packet.kind == 3 {
                    if packet.control == "stream_idle" {
                        if !packet.transition && !stop.load(Ordering::Acquire) {
                            let _ = tx.send(Event::StreamIdle(
                                epoch,
                                Confirmation {
                                    received: Instant::now(),
                                    desktop: packet.desktop_generation,
                                    geometry: packet.geometry,
                                    signed_out: packet.signed_out,
                                    input: packet.input_target,
                                },
                            ));
                        }
                        return Ok(());
                    }
                    if handoff.control(&packet) {
                        publish(
                            if packet.control == "desktop_unavailable" && !packet.signed_out {
                                DisplayChange::Paused
                            } else {
                                DisplayChange::Clear
                            },
                        )
                    }
                    if packet.reset_decoder {
                        decoder = Some(Decoder::new(packet.h264, packet.jpeg_regions)?);
                    }
                    return Ok(());
                }
                let decoder = decoder
                    .as_mut()
                    .ok_or_else(|| io::Error::other("Missing video header"))?;
                let Some(frame) = decoder.decode(packet.kind, &packet.payload)? else {
                    if !packet.transition {
                        repaint.store(true, Ordering::Release);
                    }
                    return Ok(());
                };
                if packet.transition {
                    if let Some(preview) = handoff.preview(&packet, frame) {
                        publish(DisplayChange::Preview(preview));
                    }
                    return Ok(());
                }
                match handoff.replace(&packet, &frame) {
                    Sample::Live => {}
                    Sample::Unverified => {
                        repaint.store(true, Ordering::Release);
                        publish(DisplayChange::Clear);
                        return Ok(());
                    }
                    Sample::BlankSignIn { keep_preview } => {
                        // The authenticated stream owner decides whether and
                        // when it is safe to ask for a replacement sample.
                        repaint.store(true, Ordering::Release);
                        if !keep_preview {
                            publish(DisplayChange::Clear);
                        }
                        return Ok(());
                    }
                }
                let codec = if packet.h264 {
                    "H.264"
                } else if packet.jpeg_fallback {
                    "JPEG fallback"
                } else {
                    "JPEG"
                };
                publish(DisplayChange::Live(Picture {
                    frame,
                    input_target: packet.input_target,
                    geometry: packet.geometry,
                    received: packet.received_at.unwrap_or_else(Instant::now),
                    captured_ms: packet.captured_ms,
                    generation: packet.desktop_generation,
                    signed_out: packet.signed_out,
                    transition: false,
                    sequence: packet.sequence,
                    bytes: packet.payload.len() as u64,
                    encode_ms: packet.encode_ms,
                    codec,
                }));
                Ok(())
            });
            drop(handoff);
            if !stop.load(Ordering::Acquire) {
                let _ = tx.send(Event::StreamStopped(epoch, result));
            }
        });
    }
    pub fn pause_video(&mut self) {
        self.view.viewer.desktop_paused = false;
        self.view.viewer.warning.recover();
        self.close_chat();
        self.pause_sharing();
        self.release_keys();
        if let Some(p) = &mut self.playback {
            p.pause();
        }
        self.view.status.streaming = false;
        self.view.status.preview = false;
        self.view.status.subtitle.clear();
    }
    pub fn sync_connection_health(&mut self) {
        if let Some(p) = &mut self.playback
            && let Some(until) = p.restart_deadline
        {
            if Instant::now() >= until {
                p.restart_deadline = None;
            } else if p.session.reconnecting() && !self.view.status.ending {
                // A restart can close TLS before Windows delivers its final
                // notification. Retire this grant and rediscover the device.
                self.finish_session(Ok(()), true);
                return;
            }
        }
        if self.playback.is_some() {
            self.route_failures();
        }
        let waiting = self
            .playback
            .as_ref()
            .is_some_and(|p| p.session.reconnecting());
        if let Some(p) = &self.playback {
            self.dirty |= p.session.sync_display_route(
                self.view.status.streaming && !waiting && p.picture.is_some(),
                &mut self.view.status.route,
            );
        }
        if self.view.status.reconnecting != waiting {
            self.view.status.reconnecting = waiting;
            if waiting
                && self
                    .playback
                    .as_ref()
                    .is_some_and(|p| p.continuity.black.started)
            {
                self.view.viewer.warning.interrupt(Instant::now(), true);
            }
            self.local.viewer_frame = None;
            self.dirty = true;
        }
        self.dirty |= self.view.viewer.warning.tick(Instant::now());
    }
    pub fn update_picture(&mut self) {
        self.update_display(None);
    }
    fn update_display(&mut self, notice: Option<Confirmation>) {
        self.sync_connection_health();
        let Some(p) = &mut self.playback else { return };
        if self.view.status.ending {
            return;
        }
        if !bound_to_default() {
            self.local_desktop_locked();
            return;
        }
        if p.resume_after_unlock {
            self.start_video();
            return;
        }
        if let Some(at) = p.recover_at {
            if at <= Instant::now()
                && !self.closing
                && self.view.status.connected
                && self.view.page == Page::Screen
                && !self.minimized
                && self.local.hidden_since.is_none()
                && p.session.video_retry_ready()
            {
                self.start_video_socket(true);
            }
            return;
        }
        let changed = p.next(&mut self.view, notice);
        if self.view.viewer.desktop_paused {
            self.local.viewer_frame = None;
        }
        let live = p.fresh();
        if p.preview.is_some() || live && !self.view.status.reconnecting {
            self.view.viewer.warning.recover();
        }
        if live
            && !self.view_only
            && !self.closing
            && !self.minimized
            && self.local.hidden_since.is_none()
            && self.view.page == Page::Screen
            && !self.view.modal
            // Opening chat releases held keys. Refresh the authorized picture
            // so Ask can be selected, but never route chat keystrokes to it.
            && (!self.view.chat.open || !self.view.viewer.sign_in)
            && self.view.dropdown.is_none()
            && self.view.viewer.prefs.control
            && self.view.viewer.input_allowed
            && !self.view.viewer.phone
            && unsafe { GetForegroundWindow() } == self.hwnd
            && p.session.refresh_released_picture()
            && let Some(pic) = p.picture.as_mut()
        {
            pic.input_target = None;
        }
        if changed || live != self.view.status.streaming {
            let first_preview = p.preview.is_some() && !self.view.status.preview;
            self.view.status.streaming = live;
            self.view.status.preview = p.preview.is_some();
            p.session
                .sync_display_route(live, &mut self.view.status.route);
            if p.picture.is_some() || p.preview.is_some() {
                self.view.status.subtitle.clone_from(&p.meter.text);
            } else {
                self.view.status.subtitle.clear();
            }
            self.dirty = true;
            if first_preview {
                self.report_event("transition_video_started", None);
            }
        }
    }
    pub fn unchanged_frame(&mut self, epoch: u64, notice: Confirmation) {
        let Some(p) = &mut self.playback else { return };
        if self.view.status.ending || p.epoch != epoch || p.stop.load(Ordering::Acquire) {
            return;
        }
        self.update_display(Some(notice));
    }
    pub fn stream_stopped(&mut self, epoch: u64, result: io::Result<()>) {
        let Some(p) = &self.playback else { return };
        if p.epoch != epoch || self.view.status.ending {
            return;
        }
        if result.as_ref().is_err_and(|e| {
            matches!(
                rd_controller::remote_error_code(e),
                Some("device_shutting_down" | "session_ended")
            )
        }) {
            self.session_closed(result);
            return;
        }
        if let Err(e) = p.session.latest_heartbeat() {
            self.session_closed(Err(e));
            return;
        }
        let recover_at = recovery_deadline(&result, Instant::now());
        if let Err(e) = &result {
            if recover_at.is_none() {
                self.device_failure("stream_failed", e);
            } else if p.last_seen.is_some() {
                self.device_failure("stream_interrupted", e);
            }
        }
        // Drop the picture, clipboard baseline, pending inputs and old epoch
        // before any recovery. Never replay actions or open a new session.
        self.pause_sharing();
        self.release_keys();
        let Some(p) = &mut self.playback else { return };
        p.pause();
        self.view.viewer.desktop_paused = false;
        self.view.status.streaming = false;
        self.view.status.preview = false;
        if recover_at.is_some() {
            if p.continuity.black.started {
                self.view
                    .viewer
                    .warning
                    .interrupt(Instant::now(), self.view.status.reconnecting);
            }
            p.recover_at = recover_at;
            self.view.status.subtitle = self.view.text("ReconnectingStream").into();
        } else {
            self.view.viewer.warning.recover();
            p.retry = true;
            self.view.status.subtitle = self.view.text("ConnectionScreenInterrupted").into();
        }
        self.dirty = true;
    }
    pub fn end_session(&mut self) {
        self.pause_sharing();
        self.release_keys();
        if self.view.status.ending {
            return;
        }
        if self.view.status.connecting {
            self.cancel_connect.store(true, Ordering::Release);
            return;
        }
        let Some(p) = &mut self.playback else { return };
        self.view.status.ending = true;
        self.view.status.streaming = false;
        self.view.status.preview = false;
        p.pause();
        let session = p.session.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Event::Ended(session.end()));
        });
    }
    pub fn session_closed(&mut self, result: io::Result<()>) {
        let restart = self.playback.as_ref().is_some_and(|p| {
            p.restart_deadline
                .is_some_and(|until| Instant::now() < until)
                && result.as_ref().is_err_and(|e| {
                    rd_controller::remote_error_code(e).is_none()
                        && matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionReset
                                | io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::BrokenPipe
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::ConnectionAborted
                        )
                })
        });
        self.finish_session(result, restart);
    }

    fn finish_session(&mut self, result: io::Result<()>, restart: bool) {
        self.route_failures();
        self.local.route_failures = None;
        self.close_chat();
        let ended = result
            .as_ref()
            .err()
            .and_then(rd_controller::remote_error_code);
        let notice = match ended {
            Some("device_shutting_down") => {
                self.report_event("device_shutting_down", None);
                Some("ConnectionRemoteShuttingDown")
            }
            Some("session_ended") => Some("ConnectionSessionEnded"),
            _ => None,
        };
        if !restart
            && !self.view.status.ending
            && notice.is_none()
            && let Err(e) = &result
        {
            self.device_failure("connection_lost", e);
        }
        let returning = self.active_peer.clone().filter(|peer| {
            (restart || ended == Some("device_shutting_down"))
                && peer.platform == "windows"
                && !self.view.status.ending
                && !self.closing
                && !self.view_only
                && !self.isolated
                && !self.view.lan_only
                && self.view.can_control
                && self.view.page == Page::Screen
                && !self.minimized
                && self.local.hidden_since.is_none()
                && crate::presence::active_user()
        });
        self.pause_sharing();
        self.release_keys();
        self.set_fullscreen(false);
        self.view.files.reset();
        self.view.diagnostics = Default::default();
        self.view.viewer = Default::default();
        self.local.viewer_frame = None;
        self.playback = None;
        self.view.status.sleep_suspended = false;
        if let Some(peer) = self.active_peer.take() {
            self.view.roster.restore_ended_device(&peer.fingerprint);
        }
        self.view.status.connected = false;
        self.view.status.reconnecting = false;
        self.view.status.ending = false;
        self.view.status.streaming = false;
        self.view.status.preview = false;
        self.view.status.remote.clear();
        self.view.status.remote_id.clear();
        self.view.status.message = notice
            .map(|key| self.view.text(key).to_owned())
            .or_else(|| result.err().map(|e| e.to_string()))
            .unwrap_or_default();
        self.view.controller_finished();
        self.next_refresh = Instant::now();
        if self.closing {
            self.finish_close();
        } else if let Some(peer) = returning
            && let Some(client) = self.controller.clone()
            && client.may_manage(&peer)
        {
            self.begin_connection(client, peer, None, true);
            self.view.status.message = self.view.text("WaitingForManualSignIn").into();
        }
    }
    pub fn paint_video(&mut self, c: &Canvas) {
        let Some(p) = self.playback.as_mut() else {
            return;
        };
        if self.view.page != Page::Screen {
            return;
        }
        let b = self.view.viewer_area;
        if b.2 <= 0 || b.3 <= 0 {
            return;
        }
        let rect = b.scaled(c.dpi);
        let pic = p.picture.as_ref().filter(|_| p.fresh());
        let preview = p.preview.as_ref().filter(|_| {
            self.view.status.connected
                && !self.view.status.ending
                && !self.view.status.reconnecting
                && !self.closing
                && !self.minimized
                && self.local.hidden_since.is_none()
                && p.preview_visible()
        });
        let Some(frame) = pic.map(|v| &v.frame).or_else(|| preview.map(|v| &v.frame)) else {
            p.continuity.painted(false, None, Instant::now());
            c.fill(b, 0);
            return;
        };
        let painted = unsafe {
            rd_video::paint(
                c.dc,
                [
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                ],
                Some(frame),
                c.dpi,
                pic.map(|_| &p.cursor),
                0xd3d8dc,
            )
        };
        p.continuity
            .painted(painted.is_ok(), preview.map(|v| v.received), Instant::now());
        if painted.is_err() {
            c.fill(b, 0);
            return;
        }
        // A Windows handoff preview fills the canvas but is never live.
        let Some(pic) = pic else { return };
        let first_desktop = p.last_drawn.is_none()
            && pic.generation > 0
            && p.session
                .latest_heartbeat()
                .is_ok_and(|v| v["followDesktop"] == true);
        if p.last_drawn != Some((p.epoch, pic.sequence)) {
            p.last_drawn = Some((p.epoch, pic.sequence));
            p.presented = Some(Instant::now());
            p.drawn += 1;
        }
        if p.fresh() && !self.view.status.reconnecting {
            self.view.chat.paint_marker(c, b);
            self.view.live_badge(c, b);
        }
        if first_desktop {
            self.report_event("desktop_frame_presented", None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_legacy_picture_cannot_survive_a_lock_or_desktop_change() {
        use serde_json::json;
        let mut report = json!({"session":{"connected":true}});
        assert_eq!(ready_desktop(&report), Some((0, false)));
        report["signedOut"] = true.into();
        assert_eq!(ready_desktop(&report), Some((0, true)));
        report["desktopGeneration"] = 1.into();
        assert_eq!(ready_desktop(&report), None);
        report["desktopReady"] = false.into();
        assert_eq!(ready_desktop(&report), None);
        report["desktopReady"] = true.into();
        report["signedOut"] = false.into();
        assert_eq!(ready_desktop(&report), Some((1, false)));
        report["session"]["connected"] = false.into();
        assert_eq!(ready_desktop(&report), None);
    }

    #[test]
    fn measures_each_painted_gap_once_and_excludes_startup() {
        let mut timing = Continuity::default();
        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        for (t, picture) in [
            (0, false),
            (500, true),
            (800, false),
            (850, false),
            (960, true),
            (1110, false),
        ] {
            timing.painted(picture, None, at(t));
        }
        assert_eq!(timing.black.count, 2);
        assert_eq!(timing.black.maximum(at(1200)).as_millis(), 160);
        assert_eq!(timing.black.maximum(at(1360)).as_millis(), 250);
        timing.painted(true, Some(at(1360)), at(1360));
        timing.painted(true, Some(at(1360)), at(1410));
        timing.painted(true, None, at(1510));
        assert_eq!(timing.previews, 1);
        assert_eq!(timing.black.maximum(at(1510)).as_millis(), 250);
        assert_eq!(timing.non_live.maximum(at(1510)).as_millis(), 400);
    }
    #[test]
    fn displayed_metrics_are_cumulative_and_refresh_at_quarter_seconds() {
        let now = Instant::now();
        let mut meter = StreamMeter {
            started: Some(now),
            ..Default::default()
        };
        assert_eq!(meter.sample(125, now), Some((1000., 1.)));
        assert_eq!(meter.sample(250, now + Duration::from_millis(249)), None);
        assert_eq!(
            meter.sample(124625, now + Duration::from_millis(250)),
            Some((12., 4.))
        );
        assert_eq!(
            meter.sample(125000, now + Duration::from_secs(2)),
            Some((2., 1.))
        );
    }

    #[test]
    fn only_interrupted_video_sockets_schedule_automatic_recovery() {
        let now = Instant::now();
        let drop = Err(io::ErrorKind::ConnectionReset.into());
        assert_eq!(
            recovery_deadline(&drop, now),
            Some(now + Duration::from_millis(500))
        );
        assert_eq!(recovery_deadline(&Ok(()), now), None);
        for kind in [
            io::ErrorKind::InvalidData,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Interrupted,
        ] {
            assert_eq!(recovery_deadline(&Err(kind.into()), now), None);
        }
    }

    #[test]
    fn capture_confirmations_never_bridge_layout_or_desktop_changes() {
        let now = Instant::now();
        let geometry = Geometry {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
            layout_id: "A".into(),
        };
        let mut pic = Picture {
            frame: Frame::from_bgra(4, 4, vec![255; 64]).unwrap(),
            input_target: None,
            received: now,
            captured_ms: 0,
            geometry: geometry.clone(),
            generation: 2,
            signed_out: false,
            transition: false,
            sequence: 1,
            bytes: 64,
            encode_ms: 0.,
            codec: "JPEG",
        };
        let notice = Confirmation {
            received: now,
            desktop: 2,
            geometry,
            signed_out: false,
            input: None,
        };
        assert!(notice.matches(&pic));
        let expiry = now + Duration::from_secs(3);
        assert!(!pic.visible_at(Some(now), expiry));
        assert!(pic.visible_at(Some(now + Duration::from_secs(2)), expiry));
        pic.transition = true;
        assert!(pic.visible_at(None, now + Duration::from_millis(499)));
        assert!(!pic.visible_at(Some(now), now + Duration::from_millis(500)));
        assert!(!notice.matches(&pic));
        pic.transition = false;
        pic.signed_out = true;
        assert!(!notice.matches(&pic));
        let mut locked = Confirmation {
            received: now,
            desktop: 2,
            geometry: pic.geometry.clone(),
            signed_out: true,
            input: None,
        };
        // One quiet minute with an unchanged, verified image. A silent
        // source still expires after three seconds, including at sign-in.
        for n in 1..=30 {
            let at = now + Duration::from_secs(n * 2);
            assert!(pic.visible_at(Some(locked.received), at));
            locked.received = at;
            assert!(locked.matches(&pic));
        }
        assert!(!pic.visible_at(Some(locked.received), now + Duration::from_secs(63)));
        pic.signed_out = false;
        assert!(!locked.matches(&pic));
        pic.generation = 3;
        assert!(!notice.matches(&pic));
        pic.generation = 2;
        pic.geometry.layout_id = "B".into();
        assert!(!notice.matches(&pic));
        pic.geometry.layout_id = "A".into();
        pic.received = now + Duration::from_secs(1);
        assert!(!notice.matches(&pic));
    }
}
