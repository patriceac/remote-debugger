//! The same-user bridge can inspect a visible Windows viewer. An observation
//! is single-use, short-lived, and bound to the exact signed-in desktop.
use crate::{
    App, Event,
    model::Page,
    playback::{Picture, Playback},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_controller::{Geometry, InputEvent as Input, MouseButton};
use rd_local_api::{Command, Request};
use serde_json::{Value, json};
use std::{
    io, thread,
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

pub struct Observation {
    id: String,
    session: String,
    stream: u64,
    desktop: i64,
    geometry: Geometry,
    width: u32,
    height: u32,
    time: Instant,
}
impl Observation {
    fn valid(
        &self,
        session: &str,
        stream: u64,
        desktop: i64,
        geometry: &Geometry,
        now: Instant,
    ) -> bool {
        self.session == session
            && self.stream == stream
            && self.desktop == desktop
            && self.desktop > 0
            && self.geometry == *geometry
            && now
                .checked_duration_since(self.time)
                .is_some_and(|age| age <= Duration::from_secs(20))
    }
    fn point(&self, x: i32, y: i32) -> Option<(i32, i32)> {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return None;
        }
        let g = &self.geometry;
        let convert = |v: i32, base: i32, size: i32, extent: u32| {
            i32::try_from(i64::from(base) + i64::from(v) * i64::from(size) / i64::from(extent)).ok()
        };
        Some((
            convert(x, g.x, g.width, self.width)?,
            convert(y, g.y, g.height, self.height)?,
        ))
    }
    fn events(&self, cmd: &Command) -> Option<[Input; 2]> {
        if cmd.operation == "local.viewer_click" {
            let (x, y) = self.point(cmd.x, cmd.y)?;
            let button = MouseButton::Left;
            return Some([Input::Down { x, y, button }, Input::Up { x, y, button }]);
        }
        if cmd.operation != "local.viewer_key" {
            return None;
        }
        let virtual_key = match cmd.key.as_str() {
            "enter" => 13,
            "escape" => 27,
            "tab" => 9,
            "space" => 32,
            "backspace" => 8,
            "left" => 37,
            "up" => 38,
            "right" => 39,
            "down" => 40,
            s if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() => u16::from(s.as_bytes()[0]),
            _ => return None,
        };
        let key = |down| Input::Key {
            virtual_key,
            down,
            extended: (37..=40).contains(&virtual_key),
        };
        Some([key(true), key(false)])
    }
}
enum Payload {
    Frame(io::Result<(String, String)>),
    Applied(io::Result<Value>),
}
pub struct Reply(Request, Observation, Payload);

impl App {
    fn visible_viewer(&self, session: &str) -> Option<(&Playback, &Picture)> {
        let v = &self.view;
        if self.isolated
            || self.closing
            || self.minimized
            || v.page != Page::Screen
            || !v.status.connected
            || !v.status.streaming
            || v.status.ending
            || v.modal
            || v.chat.open
            || v.dropdown.is_some()
            || !v.can_control
            || self.local.hidden_since.is_some()
            || self.session_id().as_deref() != Some(session)
            || unsafe { GetForegroundWindow() } != self.hwnd
        {
            return None;
        }
        let peer = self.active_peer.as_ref()?;
        if peer.platform != "windows" || !self.controller.as_ref()?.may_manage(peer) {
            return None;
        }
        let p = self.playback.as_ref()?;
        let pic = p.picture.as_ref()?;
        let hb = p.session.latest_heartbeat().ok()?;
        (p.fresh()
            && !pic.signed_out
            && !pic.transition
            && pic.generation > 0
            && pic.generation == v.viewer.desktop
            && hb["desktopGeneration"] == pic.generation
            && hb["desktopReady"] == true
            && hb["session"]["connected"] == true
            && hb["signedOut"] != true
            && hb["screenShareOnly"] != true
            && hb["binaryMatched"] == true)
            .then_some((p, pic))
    }
    fn bridge_input_enabled(&self, pic: &Picture) -> bool {
        !self.view_only
            && self.view.viewer.input_allowed
            && self.view.viewer.prefs.control
            && pic.input_target.is_some()
    }
    pub fn viewer_request(&mut self, request: Request) {
        if self.local.viewer_busy {
            request.fail("local_busy", "The viewer is already processing a request.");
            return;
        }
        let observed = self.local.viewer_frame.take();
        let cmd = &request.command;
        let Some((p, pic)) = self.visible_viewer(&cmd.session_id) else {
            request.fail(
                "session_changed",
                "Check the active Windows viewer and session.",
            );
            return;
        };
        let tx = self.tx.clone();
        if cmd.operation == "local.viewer_frame" {
            let image = pic.frame.clone();
            let stamp = pic.captured_ms;
            let mut item = Observation {
                id: uuid::Uuid::new_v4().simple().to_string(),
                session: cmd.session_id.clone(),
                stream: p.epoch,
                desktop: pic.generation,
                geometry: pic.geometry.clone(),
                width: 0,
                height: 0,
                time: Instant::now(),
            };
            self.local.viewer_busy = true;
            thread::spawn(move || {
                let result = (|| {
                    let (width, height, bytes) = image.jpeg_bounded(1120, 80)?;
                    item.width = width;
                    item.height = height;
                    let stamp =
                        OffsetDateTime::from_unix_timestamp_nanos(i128::from(stamp) * 1_000_000)
                            .map_err(io::Error::other)?
                            .format(&Rfc3339)
                            .map_err(io::Error::other)?;
                    Ok((stamp, STANDARD.encode(bytes)))
                })();
                let _ = tx.send(Event::ViewerCommand(Reply(
                    request,
                    item,
                    Payload::Frame(result),
                )));
            });
            return;
        }
        if !self.bridge_input_enabled(pic) {
            request.fail("input_disabled", "The viewer is in view-only mode.");
            return;
        }
        let Some(item) = observed.filter(|v| {
            v.id == cmd.frame_id
                && v.valid(
                    &cmd.session_id,
                    p.epoch,
                    pic.generation,
                    &pic.geometry,
                    Instant::now(),
                )
        }) else {
            request.fail("stale_frame", "Inspect the current Windows viewer again.");
            return;
        };
        let Some(events) = item.events(cmd) else {
            request.fail("invalid_request", "Point outside the observed frame.");
            return;
        };
        let Some(target) = pic.input_target.clone() else {
            request.fail("input_disabled", "Input is disabled.");
            return;
        };
        let session = p.session.clone();
        self.local.viewer_busy = true;
        thread::spawn(move || {
            let result = if request.cancelled() {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                session.send_inputs(&target, &events)
            };
            let _ = tx.send(Event::ViewerCommand(Reply(
                request,
                item,
                Payload::Applied(result),
            )));
        });
    }
    pub fn viewer_command_reply(&mut self, Reply(request, item, payload): Reply) {
        self.local.viewer_busy = false;
        if request.cancelled() {
            return;
        }
        let Some((_, pic)) = self.visible_viewer(&item.session).filter(|(p, f)| {
            item.valid(
                &request.command.session_id,
                p.epoch,
                f.generation,
                &f.geometry,
                Instant::now(),
            )
        }) else {
            request.fail(
                "session_changed",
                "Check the active Windows viewer and session.",
            );
            return;
        };
        match payload {
            Payload::Frame(Ok((stamp, data))) => {
                let allowed = self.bridge_input_enabled(pic);
                let result = json!({"sessionId":item.session,"frameId":item.id,"signedOut":false,
                        "inputAllowed":allowed,"encodedWidth":item.width,"encodedHeight":item.height,"capturedUtc":stamp,"data":data});
                if allowed {
                    self.local.viewer_frame = Some(item)
                }
                request.ok(result);
            }
            Payload::Applied(Ok(data)) => request.ok(
                json!({"sessionId":item.session,"frameId":item.id,"applied":data["applied"]==true}),
            ),
            Payload::Frame(Err(_)) => request.fail(
                "frame_unavailable",
                "The current picture could not be encoded.",
            ),
            Payload::Applied(Err(_)) => request.fail(
                "input_unconfirmed",
                "The viewer could not confirm the action. Inspect the current frame.",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observed_frame_expires_and_is_bound_to_desktop_stream_and_geometry() {
        let now = Instant::now();
        let g = Geometry {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
            layout_id: "monitor-1".into(),
        };
        let f = Observation {
            id: "id".into(),
            session: "session".into(),
            stream: 1,
            desktop: 2,
            geometry: g.clone(),
            width: 960,
            height: 540,
            time: now,
        };
        assert_eq!(f.point(480, 270), Some((-960, 540)));
        assert_eq!(f.point(-1, 270), None);
        assert_eq!(f.point(960, 270), None);
        assert!(f.valid("session", 1, 2, &g, now));
        assert!(!f.valid("session", 1, 2, &g, now + Duration::from_secs(21)));
        assert!(!f.valid("session", 1, 3, &g, now));
        assert!(!f.valid("session", 2, 2, &g, now));
        assert!(!f.valid("session", 1, 2, &Geometry::default(), now));
        assert!(!f.valid("another", 1, 2, &g, now));
    }
}
