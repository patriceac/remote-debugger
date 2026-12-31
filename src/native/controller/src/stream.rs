//! Adaptive screen stream receiver. A callback owns each encoded packet until
//! its return. Never discard an H.264 dependency before decoding, or show a
//! desktop on a different generation's heartbeat.
use super::{
    Session, invalid,
    relay::expired,
    session::{Desktop, State, cancelled},
    wire,
};
use serde::Deserialize;
#[path = "viewing.rs"]
mod viewing;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use viewing::ack_before_decode;

#[derive(Clone, Debug)]
pub struct StreamOptions {
    pub h264: bool,
    pub monitor: i32,
    pub fps: u32,
    pub relay_economy: bool,
    pub seconds: u32,
    /// Renew only the video socket. A positive heartbeat from this very
    /// session is mandatory before a replacement request is sent.
    pub recovering: bool,
    /// Only the visible desktop viewer opts in. Dropping its stream also
    /// cancels any in-flight LAN discovery, including the challenge socket.
    pub discover_routes: bool,
    /// The decoder produced no picture or rejected a blank sign-in sample. Only consumed on return
    /// from this stream's synchronous image callback.
    pub repaint: Option<Arc<AtomicBool>>,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            h264: false,
            monitor: 0,
            fps: 30,
            relay_economy: false,
            seconds: 12 * 3600,
            recovering: false,
            discover_routes: false,
            repaint: None,
        }
    }
}

/// Retry transport interruptions, never policy, identity or codec errors.
/// A session end or shutdown notice is terminal even on a broken socket.
pub fn recoverable_stream_error(error: &io::Error) -> bool {
    if let Some(code) = wire::remote_error_code(error) {
        return matches!(code, "stream_failed" | "session_changed" | "desktop_ending");
    }
    use io::ErrorKind::*;
    matches!(
        error.kind(),
        TimedOut
            | UnexpectedEof
            | BrokenPipe
            | ConnectionReset
            | ConnectionRefused
            | ConnectionAborted
            | NetworkUnreachable
            | HostUnreachable
            | NetworkDown
    )
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Geometry {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub layout_id: String,
}

impl Geometry {
    pub(crate) fn read(value: &Value) -> io::Result<Self> {
        let g: Self = serde_json::from_value(value.clone())
            .map_err(|_| invalid("Missing desktop geometry."))?;
        if !(1..=65536).contains(&g.width)
            || !(1..=65536).contains(&g.height)
            || g.x.checked_add(g.width).is_none()
            || g.y.checked_add(g.height).is_none()
            || g.layout_id.is_empty()
            || g.layout_id.len() > 1024
        {
            return Err(invalid("Invalid desktop geometry."));
        }
        Ok(g)
    }
}

/// Only the authenticated service can announce a transition source. A
/// replacement console is current video, never a holdable progress screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowsProgress {
    Welcome,
    SigningOut,
    CurrentSource,
}

/// Kinds 1, 2, 4 are JPEG, H.264 and JPEG region packets. Kind 3 is a
/// control, never a live picture. Its payload is empty and control is set.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub input_target: Option<super::InputTarget>,
    pub received_at: Option<std::time::Instant>,
    pub kind: u8,
    pub payload: Vec<u8>,
    pub sequence: i64,
    pub captured_ms: i64,
    pub encode_ms: f64,
    pub geometry: Geometry,
    pub desktop_generation: i64,
    pub signed_out: bool,
    pub transition: bool,
    pub h264: bool,
    pub jpeg_fallback: bool,
    pub jpeg_regions: bool,
    pub reset_decoder: bool,
    pub control: String,
    pub windows_progress: Option<WindowsProgress>,
}

struct Packet {
    kind: u8,
    sequence: i64,
    captured: i64,
    encode_ms: f64,
    data: Vec<u8>,
}

impl Packet {
    async fn read(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Self> {
        let len = input.read_u32().await? as usize;
        if !(26..=4 * 1024 * 1024).contains(&len) {
            return Err(invalid("Invalid screen packet length."));
        }
        let kind = input.read_u8().await?;
        let sequence = input.read_i64().await?;
        let captured = input.read_i64().await?;
        let encode_ms = input.read_f64().await?;
        if !(1..=4).contains(&kind)
            || (kind == 3 && sequence != -1)
            || (kind != 3 && sequence < 0)
            || !encode_ms.is_finite()
            || !(-62135596800000..=253402300799999).contains(&captured)
        {
            return Err(invalid("Invalid screen packet header."));
        }
        let mut data = vec![0u8; len - 25];
        input.read_exact(&mut data).await?;
        Ok(Self {
            kind,
            sequence,
            captured,
            encode_ms,
            data,
        })
    }
}

#[derive(Debug)]
struct Video {
    metadata: Frame,
    service: bool,
    idle_notices: bool,
    switching: bool,
    last_sequence: i64,
    h264_allowed: bool,
    regions_allowed: bool,
    sample: Option<Sample>,
}

#[derive(Debug)]
struct Sample {
    seen: Instant,
    refresh_at: Instant,
    blank: bool,
}

impl Sample {
    fn new(seen: Instant, blank: bool) -> Self {
        Self {
            seen,
            refresh_at: seen + Duration::from_millis(if blank { 120 } else { 2400 }),
            blank,
        }
    }

    fn confirm(&mut self, now: Instant) -> bool {
        if self.blank || now.duration_since(self.seen) >= Duration::from_secs(3) {
            return false;
        }
        *self = Self::new(now, false);
        true
    }
}

// Keep the same read future alive across a refresh. Starting another
// Packet::read after consuming even part of a header desynchronizes H.264.
async fn read_sample(
    input: &mut (impl AsyncRead + Unpin),
    sample: &mut Sample,
    refresh: impl Future<Output = ()>,
) -> io::Result<Packet> {
    let read = Packet::read(input);
    tokio::pin!(read);
    let request = async {
        sleep_until(sample.refresh_at).await;
        sample.refresh_at = Instant::now() + Duration::from_secs(2);
        refresh.await;
    };
    timeout_at(sample.seen + Duration::from_millis(3250), async {
        tokio::select! {
            biased;
            result = &mut read => result,
            _ = request => read.await,
        }
    })
    .await
    .map_err(expired)?
}

impl Video {
    fn start(
        data: &Value,
        generation: i64,
        follow: bool,
        windows: bool,
        options: &StreamOptions,
        interactive: bool,
    ) -> io::Result<Self> {
        if data["type"] != "stream_started" {
            return Err(invalid("Missing screen negotiation."));
        }
        let service = follow && data["serviceVideo"] == true;
        let mut video = Self {
            metadata: Frame {
                desktop_generation: generation,
                ..Default::default()
            },
            service,
            idle_notices: windows && data["streamIdle"] == true,
            switching: false,
            last_sequence: -1,
            sample: None,
            h264_allowed: options.h264,
            regions_allowed: windows && interactive,
        };
        video.configure(data, false)?;
        video.watch_first();
        Ok(video)
    }

    fn watch_first(&mut self) {
        // A quiet stream with no first picture must not wait forever. Treat
        // unseen pixels like a blank surface until a real frame arrives.
        self.sample = (self.service && self.idle_notices && !self.switching)
            .then(|| Sample::new(Instant::now(), true));
    }

    fn observed(&mut self, received: Instant, missing: bool) {
        if !self.service || !self.idle_notices || self.metadata.transition {
            self.sample = None;
        } else if !missing || !self.sample.as_ref().is_some_and(|s| s.blank) {
            // Buffered packets are not evidence of fresh pixels. In particular
            // a series of them must not push the first-picture timeout back.
            self.sample = Some(Sample::new(received, missing));
        }
    }

    fn configure(&mut self, data: &Value, codec_only: bool) -> io::Result<()> {
        if codec_only {
            // A codec notice never changes the source, layout or privileges
            // of the pixels which are already on screen.
            if data
                .get("geometry")
                .is_some_and(|g| Geometry::read(g).ok().as_ref() != Some(&self.metadata.geometry))
                || data
                    .get("desktopGeneration")
                    .is_some_and(|v| v.as_i64() != Some(self.metadata.desktop_generation))
                || data
                    .get("signedOut")
                    .is_some_and(|v| v.as_bool() != Some(self.metadata.signed_out))
                || data
                    .get("serviceVideo")
                    .is_some_and(|v| v.as_bool() != Some(self.service))
                || data.get("windowsProgress").is_some()
            {
                return Err(invalid("A video codec change cannot replace the desktop."));
            }
        } else {
            self.metadata.geometry = Geometry::read(&data["geometry"])?;
            self.metadata.signed_out = data["signedOut"] == true;
            self.metadata.jpeg_regions = self.regions_allowed && data["jpegRegions"] == true;
            if self.service && data["serviceVideo"] == true {
                self.metadata.desktop_generation = data["desktopGeneration"]
                    .as_i64()
                    .filter(|v| *v > 0)
                    .ok_or_else(|| invalid("Invalid service desktop generation."))?;
                self.switching = false;
            }
        }
        self.metadata.h264 = match data["codec"].as_str().unwrap_or("jpeg") {
            "h264" if self.h264_allowed => true,
            "jpeg" => false,
            _ => return Err(invalid("Unrequested video codec.")),
        };
        self.metadata.jpeg_fallback = !self.metadata.h264
            && data["reason"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty());
        self.metadata.windows_progress = None;
        self.metadata.transition = false;
        Ok(())
    }

    fn notice(&self, kind: &str, reset: bool) -> Frame {
        Frame {
            kind: 3,
            control: kind.to_owned(),
            reset_decoder: reset,
            sequence: -1,
            ..self.metadata.clone()
        }
    }

    fn control(&mut self, c: &Value) -> io::Result<Option<Frame>> {
        let kind = c["type"]
            .as_str()
            .ok_or_else(|| invalid("Missing stream control."))?;
        match kind {
            "session_ended" => {
                if c["shuttingDown"] == true || c["error"] == "device_shutting_down" {
                    return Err(wire::shutdown());
                }
                return Err(wire::ended());
            }
            "stream_error" if c["shuttingDown"] == true => return Err(wire::shutdown()),
            "stream_error" => return Err(wire::remote_error(c)),
            "stream_idle" if self.idle_notices => {
                if self.switching || self.metadata.transition {
                    return Ok(None);
                }
                if c["desktopUnavailable"] == true {
                    return Ok(Some(self.notice("desktop_unavailable", false)));
                }
                if (self.metadata.signed_out && !self.service)
                    || c.get("repaint").is_some()
                    || c.get("desktopUnavailable").is_some_and(|v| v != false)
                    || c.get("desktopGeneration")
                        .is_some_and(|v| v.as_i64() != Some(self.metadata.desktop_generation))
                    || c.get("geometry").is_some_and(|g| {
                        Geometry::read(g).ok().as_ref() != Some(&self.metadata.geometry)
                    })
                {
                    return Ok(None);
                }
                return Ok(Some(self.notice("stream_idle", false)));
            }
            "desktop_switching" => {
                self.switching = self.service;
                self.metadata.transition = false;
                self.metadata.windows_progress = None;
                return Ok(Some(self.notice(kind, false)));
            }
            "transition_video" if self.service && self.switching && !self.metadata.transition => {
                self.metadata.geometry = Geometry::read(&c["geometry"])?;
                self.metadata.transition = true;
                self.metadata.signed_out = true;
                self.metadata.h264 = false;
                self.metadata.jpeg_fallback = false;
                self.metadata.jpeg_regions = false;
                self.metadata.windows_progress = match c.get("windowsProgress") {
                    Some(Value::String(s)) if s == "welcome" => Some(WindowsProgress::Welcome),
                    Some(Value::String(s)) if s == "signing_out" => {
                        Some(WindowsProgress::SigningOut)
                    }
                    Some(Value::Null) => Some(WindowsProgress::CurrentSource),
                    _ => None,
                };
            }
            "codec_changed" | "stream_geometry" => {
                if self.switching && (kind != "stream_geometry" || c["serviceVideo"] != true) {
                    return Err(invalid("Missing replacement desktop source."));
                }
                self.configure(c, kind == "codec_changed")?;
                if kind == "stream_geometry" {
                    self.watch_first();
                }
            }
            _ => return Err(invalid("Unexpected screen stream control.")),
        }
        Ok(Some(self.notice(kind, true)))
    }

    fn image(&mut self, p: Packet) -> io::Result<Frame> {
        if self.switching
            && (!self.metadata.transition || p.kind != 1 || p.sequence <= self.last_sequence)
            || (p.kind == 2 && !self.metadata.h264)
            || (p.kind == 4 && !self.metadata.jpeg_regions)
            || !matches!(p.kind, 1 | 2 | 4)
        {
            return Err(invalid("Unnegotiated screen packet."));
        }
        self.last_sequence = p.sequence;
        Ok(Frame {
            kind: p.kind,
            sequence: p.sequence,
            payload: p.data,
            captured_ms: p.captured,
            encode_ms: p.encode_ms,
            ..self.metadata.clone()
        })
    }
}

async fn ack(stream: &mut (impl AsyncWrite + Unpin), sequence: i64) -> io::Result<()> {
    wire::send(stream, &json!({"sequence":sequence})).await
}

fn confirms_sign_in(frame: &Frame, desktop: &Desktop) -> bool {
    frame.signed_out
        && frame.input_target.is_none()
        && !frame.transition
        && desktop.ready
        && desktop.sign_in
        && desktop.follows
        && desktop.generation == frame.desktop_generation
}

async fn confirmed(state: &State, frame: &Frame) -> io::Result<bool> {
    let mut status = state.desktop.subscribe();
    let start = Instant::now();
    let mut next = start;
    loop {
        state.check()?;
        {
            let desktop = status.borrow_and_update();
            if desktop.generation > frame.desktop_generation {
                return Ok(false);
            }
            if desktop.generation == frame.desktop_generation && desktop.ready {
                return Ok(desktop.sign_in == frame.signed_out);
            }
        }
        let now = Instant::now();
        if now >= next {
            state.poll.notify_one();
            // The heartbeat may answer immediately with the previous
            // desktop. Bound retries yet wake as soon as the new one arrives.
            next = now
                + Duration::from_millis(if now - start < Duration::from_secs(1) {
                    25
                } else {
                    100
                });
        }
        tokio::select! {
            result=status.changed()=>result.map_err(|_|io::ErrorKind::ConnectionAborted)?,
            _=sleep_until(next)=>(),
        }
    }
}

async fn ready(state: &State, force_fresh: bool) -> io::Result<Desktop> {
    let mut status = state.desktop.subscribe();
    if force_fresh {
        state.poll.notify_one();
        status
            .changed()
            .await
            .map_err(|_| io::ErrorKind::ConnectionAborted)?;
    }
    loop {
        state.check()?;
        let current = status.borrow_and_update().clone();
        if current.ready {
            return Ok(current);
        }
        status
            .changed()
            .await
            .map_err(|_| io::ErrorKind::ConnectionAborted)?;
    }
}

async fn monitor_lan(state: &State, cancel: &AtomicBool, live: &Cell<Option<(i64, Instant)>>) {
    loop {
        sleep(Duration::from_secs(5)).await;
        let desktop = state.desktop.borrow().clone();
        let permitted = || {
            !cancel.load(Ordering::Acquire)
                && live.get().is_some_and(|(generation, time)| {
                    generation == desktop.generation && time.elapsed() < Duration::from_secs(3)
                })
                && state.current(&desktop).is_ok()
        };
        if (!desktop.android && desktop.require_tools().is_err()) || !permitted() {
            continue;
        }
        let using_lan = state
            .label
            .read()
            .is_ok_and(|label| label.as_str() == "Direct LAN");
        if state.route.should_probe_lan(using_lan) && state.route.require().await.is_ok() {
            if !desktop.android
                && let Some(candidate) =
                    super::discovery::active_lan(&state.route.network, &state.route.peer, permitted)
                        .await
                && permitted()
            {
                state.route.note_lan(candidate);
            } else if permitted() {
                let _ = state.prefer_advertised().await;
            }
        }
    }
}

impl Session {
    /// Transfer encoded packets in wire order. The caller must decode in order
    /// and discard replaced display frames rather than queuing screenshots.
    pub fn stream(
        &self,
        options: &StreamOptions,
        cancel: &AtomicBool,
        mut receive: impl FnMut(Frame) -> io::Result<()>,
    ) -> io::Result<()> {
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        let state = self.state();
        state.require_owner()?;
        self.runtime.block_on(async {
            let live = Cell::<Option<(i64, Instant)>>::new(None);
            let mut display = |frame: Frame| {
                let generation = frame.desktop_generation;
                let codec_only = frame.kind == 3 && frame.control == "codec_changed";
                let active = !frame.transition && (frame.kind != 3
                    || frame.control == "stream_idle" && live.get().is_some_and(|(previous, _)| previous == generation));
                receive(frame)?;
                let accepted = !options.repaint.as_ref().is_some_and(|r| r.load(Ordering::Acquire));
                if !codec_only {
                    live.set((active && accepted).then(|| (generation, Instant::now())));
                }
                Ok(())
            };
            let guard = async {
                loop {
                    state.check()?;
                    sleep(Duration::from_millis(100)).await;
                }
            };
            let discover = options.discover_routes && !state.route.peer.support_id.is_empty();
            let (probed, first_route) = tokio::sync::oneshot::channel();
            tokio::select! {
                biased;
                _=cancelled(cancel)=>Ok(()),
                loss=guard=>loss,
                recovery=state.refresh_recovered_video(cancel, || live.get().map(|(generation, _)| generation)),
                    if state.route.peer.platform == "windows" => recovery,
                routes=async {
                    state.prefer_advertised().await?;
                    let _ = probed.send(());
                    monitor_lan(state, cancel, &live).await;
                    Ok(())
                }, if discover => routes,
                result=async {
                    // A slow mapping may finish for subsequent sockets, but
                    // never block the live viewer for its entire lifetime.
                    if discover {
                        let _ = timeout(Duration::from_millis(1500), first_route).await;
                    }
                    run(state,options,cancel,&mut display).await
                }=>result,
            }
        })
    }
}

async fn run(
    state: &State,
    options: &StreamOptions,
    cancel: &AtomicBool,
    receive: &mut impl FnMut(Frame) -> io::Result<()>,
) -> io::Result<()> {
    if options.recovering {
        // State::beat verifies that this is the same authenticated session
        // even across a change in desktop generation or capture process.
        ready(state, true).await?;
        state.require_owner()?;
    }
    let (mut client, label) = timeout(Duration::from_secs(30), state.route.open(false))
        .await
        .map_err(expired)??;
    state.set_route(label);
    let mut viewing = crate::session::input::Viewing::begin(state);
    let mut monitor = options.monitor;
    let mut fresh = false;
    let transport_id = uuid::Uuid::new_v4().simple().to_string();
    loop {
        let desktop = ready(state, fresh).await?;
        let viewing::Viewing {
            windows,
            follow,
            interactive,
            args,
            seconds,
        } = viewing::Options {
            android: desktop.android,
            follow: desktop.follows,
            pause: true,
            economy: options.relay_economy,
            h264: options.h264,
            fps: options.fps,
            monitor,
            seconds: options.seconds,
        }
        .negotiate(label);
        let mut request = state.request("screen.stream", args, seconds)?;
        request.id.clone_from(&transport_id);
        request.desktop_generation = desktop.generation;
        let mut reply = timeout(Duration::from_secs(30), async {
            wire::send(&mut client, &request).await?;
            wire::read(&mut client).await
        })
        .await
        .map_err(expired)??;
        if reply["id"] != transport_id {
            return Err(invalid("Unexpected stream reply."));
        }
        if reply["ok"] != true {
            if follow && reply["error"] == "session_changed" && reply["keepAlive"] == true {
                viewing.clear();
                receive(Frame {
                    kind: 3,
                    control: "desktop_switching".into(),
                    ..Default::default()
                })?;
                fresh = true;
                monitor = 0;
                continue;
            }
            return Err(wire::remote_error(&reply));
        }
        let init = reply["data"].take();
        if init["shuttingDown"] == true || init["error"] == "device_shutting_down" {
            return Err(wire::shutdown());
        }
        let mut video = Video::start(
            &init,
            desktop.generation,
            follow,
            windows,
            options,
            interactive,
        )?;
        if let Ok(mut info) = state.transports.write() {
            label.clone_into(&mut info.screen_route);
            info.screen.clone_from(&transport_id);
        }
        receive(video.notice("stream_started", true))?;
        loop {
            let packet = if let Some(last) = video.sample.as_mut() {
                read_sample(
                    &mut client,
                    last,
                    viewing.refresh_sample(
                        video.metadata.desktop_generation,
                        video.metadata.signed_out,
                    ),
                )
                .await?
            } else if video.idle_notices && !video.metadata.signed_out {
                timeout(Duration::from_secs(8), Packet::read(&mut client))
                    .await
                    .map_err(expired)??
            } else {
                Packet::read(&mut client).await?
            };
            state.check()?;
            if cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            let received = Instant::now();
            if packet.kind == 3 {
                let info: Value = serde_json::from_slice(&packet.data)?;
                let notice = video.control(&info)?;
                ack(&mut client, -1).await?;
                if let Some(mut frame) = notice {
                    if frame.control == "stream_idle" {
                        // Idle notices can renew a matching view, never grant
                        // fresh control or turn a transition into a live frame.
                        let current = if frame.signed_out {
                            let verified = confirms_sign_in(&frame, &state.desktop.borrow());
                            if verified {
                                viewing.idle(&mut frame);
                            }
                            verified
                        } else {
                            viewing.idle(&mut frame)
                        };
                        if current
                            && video
                                .sample
                                .as_mut()
                                .is_none_or(|sample| sample.confirm(received))
                        {
                            receive(frame)?;
                        }
                        continue;
                    }
                    if frame.control != "codec_changed" {
                        if frame.control != "stream_geometry" {
                            video.sample = None;
                        }
                        viewing.clear();
                    }
                    if matches!(
                        frame.control.as_str(),
                        "desktop_switching" | "stream_geometry" | "desktop_unavailable"
                    ) {
                        state.poll.notify_one();
                    }
                    receive(frame)?;
                }
                if follow && info["type"] == "desktop_switching" && info["followDesktop"] == true {
                    fresh = true;
                    monitor = 0;
                    break;
                }
                continue;
            }
            let mut frame = video.image(packet)?;
            frame.received_at = Some(received.into_std());
            let sequence = frame.sequence;
            let immediate = ack_before_decode(windows, label, frame.kind);
            if immediate {
                ack(&mut client, sequence).await?;
            }
            let allowed = if frame.transition {
                received.elapsed() < Duration::from_millis(500)
            } else if video.service {
                timeout_at(received + Duration::from_secs(3), confirmed(state, &frame))
                    .await
                    .map_err(expired)??
            } else {
                true
            };
            if allowed && !cancel.load(Ordering::Acquire) {
                state.check()?;
                viewing.observe(&mut frame)?;
                receive(frame)?;
                let redraw = options
                    .repaint
                    .as_ref()
                    .is_some_and(|r| r.swap(false, Ordering::AcqRel));
                if redraw {
                    viewing.clear();
                }
                video.observed(received, redraw);
            }
            if !immediate {
                ack(&mut client, sequence).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_video_transport_drop_can_retry_but_end_shutdown_or_denial_never_do() {
        let mut video = Video::start(
            &config(),
            4,
            true,
            true,
            &StreamOptions {
                h264: true,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        for (notice, code, again) in [
            (
                json!({"type":"stream_error","error":"stream_failed"}),
                "stream_failed",
                true,
            ),
            (
                json!({"type":"stream_error","error":"session_changed"}),
                "session_changed",
                true,
            ),
            (
                json!({"type":"stream_error","error":"desktop_ending"}),
                "desktop_ending",
                true,
            ),
            (json!({"type":"session_ended"}), "session_ended", false),
            (
                json!({"type":"session_ended","shuttingDown":true}),
                "device_shutting_down",
                false,
            ),
            (
                json!({"type":"stream_error","error":"access_denied"}),
                "access_denied",
                false,
            ),
            (
                json!({"type":"stream_error","error":"cancelled_or_timeout"}),
                "cancelled_or_timeout",
                false,
            ),
            (
                json!({"type":"stream_error","error":"consent_required"}),
                "consent_required",
                false,
            ),
        ] {
            let e = video.control(&notice).unwrap_err();
            assert_eq!(wire::remote_error_code(&e), Some(code));
            assert_eq!(recoverable_stream_error(&e), again);
        }
        assert!(recoverable_stream_error(
            &io::ErrorKind::UnexpectedEof.into()
        ));
        assert!(recoverable_stream_error(
            &io::ErrorKind::ConnectionReset.into()
        ));
        assert!(!recoverable_stream_error(&invalid("malformed image")));
        assert!(!recoverable_stream_error(
            &io::ErrorKind::PermissionDenied.into()
        ));
    }

    #[test]
    fn android_rotation_and_ack_timing_follow_capabilities() {
        let mut data = json!({"type":"stream_started","codec":"jpeg","signedOut":false,
            "geometry":{"x":0,"y":0,"width":1080,"height":1920,"layoutId":"portrait"}});
        let options = StreamOptions {
            h264: true,
            ..Default::default()
        };
        let mut v = Video::start(&data, 0, false, false, &options, false).unwrap();
        assert!(!v.service && !v.metadata.h264 && !v.metadata.jpeg_regions);
        data["geometry"] = json!({"x":0,"y":0,"width":1920,"height":1080,"layoutId":"landscape"});
        data["codec"] = "h264".into();
        data["type"] = "stream_geometry".into();
        let changed = v.control(&data).unwrap().unwrap();
        assert!(changed.reset_decoder && changed.h264 && changed.geometry.layout_id == "landscape");
        let fallback = v
            .control(&json!({"type":"codec_changed","codec":"jpeg","reason":"encoder unavailable"}))
            .unwrap()
            .unwrap();
        assert!(fallback.jpeg_fallback && !fallback.h264);
        assert!(
            !v.control(&json!({"type":"codec_changed","codec":"jpeg","reason":" "}))
                .unwrap()
                .unwrap()
                .jpeg_fallback
        );
        for label in ["Direct LAN", "Relay", "Direct WAN"] {
            assert!(ack_before_decode(true, label, 1) && ack_before_decode(true, label, 2));
            assert!(!ack_before_decode(true, label, 4) && !ack_before_decode(false, label, 1));
            assert_eq!(ack_before_decode(false, label, 2), label == "Direct WAN");
        }
        let end = v
            .control(&json!({"type":"session_ended","error":"device_shutting_down"}))
            .unwrap_err();
        assert_eq!(end.kind(), io::ErrorKind::ConnectionAborted);
    }
    fn config() -> Value {
        json!({"type":"stream_started","geometry":{"x":0,"y":0,"width":1920,"height":1080,"layoutId":"A"},
            "codec":"h264","signedOut":false,"jpegRegions":true,"serviceVideo":true,"streamIdle":true,"desktopGeneration":4})
    }
    #[test]
    fn a_codec_notice_cannot_switch_sources_or_forge_a_progress_screen() {
        let start = config();
        let options = StreamOptions {
            h264: true,
            ..Default::default()
        };
        let mut v = Video::start(&start, 4, true, true, &options, true).unwrap();
        let codec = json!({"type":"codec_changed","codec":"jpeg"});
        let first = v.sample.as_ref().unwrap().seen;
        v.observed(first + Duration::from_millis(100), true);
        assert_eq!(v.sample.as_ref().unwrap().seen, first);
        assert!(
            !v.sample
                .as_mut()
                .unwrap()
                .confirm(first + Duration::from_secs(2))
        );
        let n = v.control(&codec).unwrap().unwrap();
        assert_eq!(v.sample.as_ref().unwrap().seen, first);
        assert!(n.reset_decoder && !n.h264 && n.desktop_generation == 4);
        for (field, value) in [
            ("signedOut", json!(true)),
            ("geometry", json!({})),
            ("desktopGeneration", json!(5)),
            ("windowsProgress", json!("welcome")),
            ("serviceVideo", json!(false)),
        ] {
            let mut bad = codec.clone();
            bad[field] = value;
            assert!(v.control(&bad).is_err());
        }
        for value in [
            None,
            Some(json!(null)),
            Some(json!("Welcome")),
            Some(json!(false)),
            Some(json!("")),
        ] {
            v.control(&json!({"type":"desktop_switching"})).unwrap();
            let mut source = json!({"type":"transition_video","geometry":start["geometry"]});
            let permitted = value == Some(Value::Null);
            if let Some(label) = value {
                source["windowsProgress"] = label;
            }
            assert_eq!(
                v.control(&source).unwrap().unwrap().windows_progress,
                permitted.then_some(WindowsProgress::CurrentSource)
            );
            assert!(v.control(&codec).is_err());
        }
    }
    #[test]
    fn unchanged_sign_in_is_video_only_and_ends_on_desktop_change() {
        let mut start = config();
        start["signedOut"] = true.into();
        let options = StreamOptions {
            h264: true,
            ..Default::default()
        };
        let mut video = Video::start(&start, 4, true, true, &options, true).unwrap();
        let idle = json!({"type":"stream_idle"});
        let notice = video.control(&idle).unwrap().unwrap();
        assert_eq!(notice.control, "stream_idle");
        assert!(notice.input_target.is_none() && notice.payload.is_empty());
        let mut desktop = Desktop {
            generation: 4,
            ready: true,
            sign_in: true,
            follows: true,
            restricted: true,
            android: false,
            report: Value::Null,
        };
        assert!(confirms_sign_in(&notice, &desktop));
        desktop.ready = false;
        assert!(!confirms_sign_in(&notice, &desktop));
        desktop.ready = true;
        desktop.sign_in = false;
        assert!(!confirms_sign_in(&notice, &desktop));
        desktop.sign_in = true;
        desktop.generation = 5;
        assert!(!confirms_sign_in(&notice, &desktop));
        assert!(
            video
                .control(&json!({"type":"stream_idle","repaint":{}}))
                .unwrap()
                .is_none()
        );
        video.control(&json!({"type":"desktop_switching"})).unwrap();
        assert!(video.control(&idle).unwrap().is_none());
        let mut unbound = Video::start(&start, 4, false, true, &options, true).unwrap();
        assert!(unbound.control(&idle).unwrap().is_none());
    }
    #[test]
    fn switching_retires_old_h264_and_region_canvas() {
        let mut start = config();
        let options = StreamOptions {
            h264: true,
            ..Default::default()
        };
        let mut video = Video::start(&start, 4, true, true, &options, true).unwrap();
        assert!(video.metadata.h264 && video.metadata.jpeg_regions);
        let idle = json!({"type":"stream_idle"});
        let status = video.control(&idle).unwrap().unwrap();
        assert_eq!(status.control, "stream_idle");
        assert_eq!(status.desktop_generation, 4);
        assert!(
            !status.reset_decoder && status.payload.is_empty() && status.input_target.is_none()
        );
        assert!(
            video
                .control(&json!({"type":"stream_idle","desktopGeneration":3}))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            video
                .control(&json!({"type":"stream_idle","desktopUnavailable":true}))
                .unwrap()
                .unwrap()
                .control,
            "desktop_unavailable"
        );
        video.control(&json!({"type":"desktop_switching"})).unwrap();
        assert!(video.control(&idle).unwrap().is_none());
        let notice=video.control(&json!({"type":"transition_video","geometry":start["geometry"],"windowsProgress":"welcome"}))
            .unwrap().unwrap();
        assert!(
            notice.transition
                && notice.signed_out
                && notice.reset_decoder
                && !notice.h264
                && !notice.jpeg_regions
        );
        assert!(
            video
                .image(Packet {
                    kind: 2,
                    sequence: 1,
                    captured: 1,
                    encode_ms: 1.0,
                    data: vec![0]
                })
                .is_err()
        );
        start["type"] = "stream_geometry".into();
        start["desktopGeneration"] = 5.into();
        let notice = video.control(&start).unwrap().unwrap();
        assert!(notice.h264 && !notice.transition && !notice.signed_out && notice.reset_decoder);
        assert_eq!(notice.desktop_generation, 5);
    }
    #[test]
    fn a_blank_or_expired_frame_cannot_be_renewed_by_an_idle_notice() {
        let now = Instant::now();
        let mut blank = Sample::new(now, true);
        assert!(blank.refresh_at < now + Duration::from_millis(250));
        assert!(!blank.confirm(now + Duration::from_secs(2)));
        let mut live = Sample::new(now, false);
        assert!(live.confirm(now + Duration::from_secs(2)));
        assert!(!live.confirm(now + Duration::from_secs(5)));
    }

    #[tokio::test]
    async fn a_late_capture_requests_new_pixels_without_losing_a_partial_header() {
        use tokio::io::AsyncWriteExt;
        let (mut viewer, mut peer) = tokio::io::duplex(128);
        peer.write_all(&[0, 0]).await.unwrap();
        let last = Instant::now() - Duration::from_millis(2410);
        let packet = read_sample(&mut viewer, &mut Sample::new(last, false), async {
            peer.write_all(&[0, 26, 1]).await.unwrap();
            peer.write_i64(42).await.unwrap();
            peer.write_i64(1000).await.unwrap();
            peer.write_f64(3.5).await.unwrap();
            peer.write_u8(17).await.unwrap();
        })
        .await
        .unwrap();
        assert_eq!((packet.sequence, packet.data), (42, vec![17]));

        // A refresh response alone must never keep a stalled picture alive.
        let stale = Instant::now() - Duration::from_secs(20);
        let error = read_sample(&mut viewer, &mut Sample::new(stale, false), async {})
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(recoverable_stream_error(&error));
    }

    #[tokio::test]
    async fn parses_big_endian_packed_header_and_acks_sequence() {
        use tokio::io::AsyncWriteExt;
        let mut packet = Vec::new();
        packet.write_u32(27).await.unwrap();
        packet.write_u8(1).await.unwrap();
        packet.write_i64(42).await.unwrap();
        packet.write_i64(1000).await.unwrap();
        packet.write_f64(3.5).await.unwrap();
        packet.write_all(&[1, 2]).await.unwrap();
        let image = Packet::read(&mut packet.as_slice()).await.unwrap();
        assert_eq!(image.data, [1, 2]);
        assert_eq!(image.encode_ms, 3.5);
        let mut out = Vec::new();
        ack(&mut out, image.sequence).await.unwrap();
        assert_eq!(
            wire::read(&mut out.as_slice()).await.unwrap(),
            json!({"sequence":42})
        );
    }
}
