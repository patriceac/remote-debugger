//! Same-login commands dispatched on the UI thread after the pipe layer has
//! checked both peers. IDs are per desktop and never grant lasting access.
use crate::{App, Event, model::*};
use rd_controller::Peer;
use rd_local_api::{
    Event as LocalEvent, Instance, Request, controller_id, device_id, incoming::Share,
};
use serde_json::{Value, json};
use std::{
    io,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// Report the source independently of the pixels. When the screen is black
// this distinguishes a desktop transition from a stalled capture.
fn video_source(heartbeat: &Value) -> &'static str {
    if heartbeat["platform"] == "android" {
        "android"
    } else if heartbeat["desktopReady"] == false {
        "changing"
    } else if heartbeat["signedOut"] == true {
        "sign_in"
    } else if heartbeat["signedOut"] == false {
        "windows"
    } else {
        "unknown"
    }
}

// A refreshed invitation can change during pairing. The selected device,
// platform and authenticated peer must still identify the same machine.
fn requested_peer(desktop: &str, id: &str, selected: &Peer, connected: &Peer) -> bool {
    selected.platform == connected.platform
        && selected
            .fingerprint
            .eq_ignore_ascii_case(&connected.fingerprint)
        && device_id(
            desktop,
            &selected.platform,
            &selected.fingerprint,
            &selected.support_id,
        ) == id
}

#[derive(Default)]
pub struct Local {
    // Alternate profiles cannot see or signal the installed support session.
    pub separate: bool,
    pub loopback: bool,
    pub receiver: bool,
    #[cfg(feature = "native-host")]
    pub support_changed: bool,
    pub instance: Option<Instance>,
    pub viewer_frame: Option<crate::viewer_commands::Observation>,
    pub viewer_busy: bool,
    pub pending_discovery: Vec<(Request, (u64, i64))>,
    pub selection_revision: u64,
    pub(super) discovering: bool,
    pub connect: Option<Request>,
    pub route_failures: Option<std::sync::mpsc::Receiver<(&'static str, io::ErrorKind)>>,
    pub ending: Option<Request>,
    ending_receiver: Option<(Request, Instant)>,
    pub generation: i64,
    pub list_generation: u64,
    pub hidden_since: Option<Instant>,
}

impl Local {
    pub fn new(separate: bool, loopback: bool) -> Self {
        Self {
            separate,
            loopback,
            ..Default::default()
        }
    }
}
impl App {
    pub fn claim(&mut self, silent: bool) -> io::Result<bool> {
        if self.isolated {
            return Ok(true);
        }
        let tx = self.tx.clone();
        #[cfg(feature = "embedded")]
        let claim = Instance::claim_panel;
        #[cfg(not(feature = "embedded"))]
        let claim = Instance::claim;
        let Some(instance) = claim(silent || self.view_only, move |event| {
            tx.send(Event::Local(event)).is_ok()
        })?
        else {
            if self.view_only {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Close the existing workspace before starting a view-only session.",
                ));
            }
            return Ok(false);
        };
        self.local.instance = Some(instance);
        if silent {
            self.local.hidden_since = Some(Instant::now());
        }
        Ok(true)
    }
    fn target(&self) -> &str {
        self.local
            .instance
            .as_ref()
            .map(Instance::target_id)
            .unwrap_or("")
    }
    pub fn session_id(&self) -> Option<String> {
        self.playback.as_ref().map(|_| {
            controller_id(
                self.target(),
                self.local.generation,
                !self.view.status.reconnecting,
            )
        })
    }
    pub(super) fn pairing_cancelled(&self, peer: &Peer) -> bool {
        self.local.connect.as_ref().is_some_and(|request| {
            request.cancelled()
                || !crate::presence::active_user()
                || !self.active_peer.as_ref().is_some_and(|selected| {
                    requested_peer(self.target(), &request.command.device_id, selected, peer)
                })
        })
    }
    pub fn local_state(&self) -> Value {
        let s = &self.view.status;
        let presence = &self.view.presence;
        let local = self.local.separate || self.local.receiver;
        let receiving = if local {
            presence.receiving
        } else {
            crate::tray::incoming_share()
        };
        let receiver_id = if receiving && !self.local.separate {
            Share::current().map(|share| share.session_id(self.target()))
        } else {
            None
        };
        let state = s.controller_state();
        let view = if self.local.hidden_since.is_some() {
            "tray"
        } else if self.view.page == Page::Give {
            "give_control"
        } else {
            "take_control"
        };
        let video=self.playback.as_ref().map(|p| {
            let (gaps, longest, non_live, previews) = p.continuity();
            json!({
            "framesPresented":p.drawn,"framesReceived":p.frame_count,"unchangedConfirmations":p.confirmations,
            "blackouts":gaps,"maxBlackMs":longest,"videoRestarts":p.socket_recoveries,
            "maxNonLiveMs":non_live,"previewFrames":previews,
            "manualInputReady":self.active_picture().is_some(),
            "controlEnabled":self.view.viewer.prefs.control && !self.view_only && !self.view.viewer.view_only,
            "live":!s.reconnecting&&p.fresh()&&p.picture.as_ref().is_some_and(|f|p.last_drawn==Some((p.epoch,f.sequence))),
            "width":p.picture.as_ref().map(|v|v.frame.width),"height":p.picture.as_ref().map(|v|v.frame.height),
            "sequence":p.picture.as_ref().map(|v|v.sequence),"route":p.session.route(),
            "source":p.session.latest_heartbeat().ok().as_ref().map(video_source),
            "frameAgeMs":p.picture.as_ref().map(|v|v.received.elapsed().as_millis()),
            "sampleAgeMs":p.last_seen.map(|t|t.elapsed().as_millis())
            })
        });
        json!({
            "version":VERSION,"view":view,"viewOnly":self.view_only,
            "receiver":{"state":presence.receiver_state(receiving),"sessionId":receiver_id,
                "listening":presence.ready,"relayConnected":presence.relay,
                "mobileController":presence.mobile_controller,"startedUtc":presence.started_utc,
                "disconnectDeadlineUtc":presence.disconnect_deadline_utc},
            "controller":{"state":state,"sessionId":self.session_id(),
                "device":s.connected.then_some(&s.remote),"route":s.connected.then_some(&s.route),"video":video}
        })
    }
    pub fn invalidate_discovery(&mut self) {
        self.next_refresh = Instant::now();
        self.local.list_generation = self.local.list_generation.wrapping_add(1);
        self.local.selection_revision = self.local.selection_revision.wrapping_add(1);
    }
    pub fn show_window(&mut self) {
        let from_tray = self.local.hidden_since.take().is_some();
        if from_tray || self.minimized {
            self.invalidate_discovery()
        }
        if from_tray
            && self.view.page == Page::Connection
            && self.view.status.can_choose_device()
            && !self.view.modal
            && !self.view.device_modal()
            && !self.view.phone_modal()
        {
            self.view.focus = None;
            self.view.roster.reveal();
        }
        unsafe {
            if IsIconic(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_RESTORE);
            } else if IsWindowVisible(self.hwnd) == 0 {
                ShowWindow(
                    self.hwnd,
                    if self.maximized {
                        SW_SHOWMAXIMIZED
                    } else {
                        SW_SHOWNORMAL
                    },
                );
            }
            SetForegroundWindow(self.hwnd);
        }
        self.minimized = false;
        if self.view.page == Page::Screen
            && self
                .playback
                .as_ref()
                .is_some_and(|p| p.stop.load(Ordering::Acquire))
        {
            self.start_video()
        }
        self.dirty = true;
    }
    pub fn hide_window(&mut self) {
        self.invalidate_discovery();
        self.close_phone();
        self.local.hidden_since = Some(Instant::now());
        self.pause_video();
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }
    pub fn local_tick(&mut self) {
        if !self.closing {
            self.tray_update(true);
        }
        let now = Instant::now();
        if let Some((request, by)) = self.local.ending_receiver.take()
            && !request.cancelled()
        {
            if !crate::tray::incoming_share() && Share::current().is_none() {
                self.next_presence = now;
                request.ok(self.local_state());
            } else if now >= by {
                request.fail(
                    "end_unconfirmed",
                    "Could not confirm termination. Check local_status again.",
                );
            } else {
                self.local.ending_receiver = Some((request, by));
            }
        }
        self.local
            .pending_discovery
            .retain(|(req, _)| !req.cancelled());
        if self.local.connect.as_ref().is_some_and(Request::cancelled) {
            self.cancel_connect.store(true, Ordering::Release)
        }
        if self
            .local
            .hidden_since
            .is_some_and(|time| now.duration_since(time) > Duration::from_secs(12))
            && !self.local.receiver
            && !self.view.status.connected
            && !self.view.status.connecting
            && !self.view.status.refreshing
            && self.local.pending_discovery.is_empty()
            && self.local.ending_receiver.is_none()
            && !self.view.modal
            && !self.closing
            && !self.installed_busy
        {
            self.closing = true;
            self.finish_close()
        }
    }
    pub fn dispatch(&mut self, event: LocalEvent) {
        self.sync_connection_health();
        if let Some(time) = self.local.hidden_since.as_mut() {
            *time = Instant::now();
        }
        let LocalEvent::Request(request) = event else {
            if crate::presence::active_user() {
                self.show_window();
            }
            return;
        };
        if request.cancelled() {
            return;
        }
        let op = request.command.operation.as_str();
        let s = &self.view.status;
        if op != "local.status"
            && (self.installed_busy
                || self.local.ending_receiver.is_some()
                || self.closing
                || self.view.modal
                || self.view.device_modal()
                || self.view.phone_modal()
                || (s.ending || s.connecting))
        {
            request.fail(
                "local_busy",
                "The desktop is busy. Check local_status again.",
            );
            return;
        }
        if matches!(
            op,
            "local.connect" | "local.viewer_frame" | "local.viewer_click" | "local.viewer_key"
        ) && !crate::presence::active_user()
        {
            request.fail(
                "local_busy",
                "The Windows controller desktop is not available.",
            );
            return;
        }
        match op {
            "local.status" => request.ok(self.local_state()),
            "local.view" => {
                let view = request.command.view.as_str();
                match view {
                    "tray" if !s.connected => self.hide_window(),
                    "tray" => {
                        request.fail("local_busy", "The active session must stay visible.");
                        return;
                    }
                    "give_control" | "take_control" | "restore" => {
                        if view == "take_control" && !self.view.can_control {
                            request
                                .fail("access_denied", "Take control is unavailable on this PC.");
                            return;
                        }
                        if view == "take_control" {
                            self.action(Action::Take)
                        }
                        if view == "give_control" {
                            self.action(Action::Page(Page::Give))
                        }
                        self.show_window();
                    }
                    _ => {
                        request.fail("invalid_request", "Invalid view.");
                        return;
                    }
                }
                request.ok(self.local_state())
            }
            "local.devices" | "local.connect" => {
                let Some(client) = self.controller.clone() else {
                    request.fail(
                        "access_denied",
                        "Connecting requires an enrolled private controller.",
                    );
                    return;
                };
                // A code entered in the visible LAN form belongs to that
                // selection. Reject automation before discovery changes it.
                if op == "local.connect" && client.lan_only() {
                    request.fail(
                        "access_denied",
                        "Pair from the visible desktop with a six-digit code.",
                    );
                    return;
                }
                if self.local.loopback {
                    // Loopback has manual code pairing only. Never broadcast
                    // on the LAN or query a private relay for this workspace.
                    request.ok(json!({"devices":[]}));
                    return;
                }
                if (op == "local.connect"
                    && (s.connected
                        || self
                            .local
                            .pending_discovery
                            .iter()
                            .any(|(r, _)| r.command.operation == "local.connect")))
                    || self.local.pending_discovery.len() >= 8
                {
                    request.fail(
                        "local_busy",
                        "A controller session or operation is already active.",
                    );
                    return;
                }
                self.local.pending_discovery.push((
                    request,
                    (self.local.selection_revision, self.local.generation),
                ));
                if !self.local.discovering {
                    self.local.discovering = true;
                    let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        // The CLI does not need version checks or update reports.
                        let result =
                            client
                                .discover_presence_with_fallback()
                                .map(|(mut rows, _)| {
                                    rows.sort_by_cached_key(|p| p.name.to_uppercase());
                                    rows
                                });
                        let _ = tx.send(Event::LocalDiscovery(result));
                    });
                }
            }
            "local.end_support" if request.command.role == "receiver" => {
                // This targets only the tray instance named by local.status.
                // Never fall through to the outgoing controller command.
                let accepted = !self.isolated
                    && !self.local.separate
                    && !self.view_only
                    && crate::tray::incoming_share()
                    && Share::current().is_some_and(|share| {
                        share.session_id(self.target()) == request.command.session_id
                            && !request.cancelled()
                            && share.request_end()
                    });
                if accepted {
                    self.local.ending_receiver =
                        Some((request, Instant::now() + Duration::from_secs(5)));
                } else {
                    request.fail(
                        "session_changed",
                        "Check the current receiving session with local_status.",
                    );
                }
            }
            "local.end_support" => {
                if request.command.role != "controller"
                    || self.session_id().as_deref() != Some(&request.command.session_id)
                {
                    request.fail(
                        "session_changed",
                        "The selected session changed. Check local_status again.",
                    );
                    return;
                }
                self.local.ending = Some(request);
                self.end_session()
            }
            "local.viewer_frame" | "local.viewer_click" | "local.viewer_key" => {
                self.viewer_request(request)
            }
            _ => request.fail("invalid_request", "Unsupported operation."),
        }
    }
    pub fn after_discovery(&mut self, result: io::Result<Vec<Peer>>) {
        self.local.discovering = false;
        for (request, (revision, generation)) in std::mem::take(&mut self.local.pending_discovery) {
            if request.cancelled() {
                continue;
            }
            let Ok(rows) = &result else {
                request.fail("device_unavailable", "Device discovery did not complete.");
                continue;
            };
            let peers:Vec<_>=rows.iter().enumerate()
                .filter(|(_,peer)|peer.online&&!peer.support_id.is_empty()&&matches!(peer.platform.as_str(),"android"|"windows"))
                .map(|(index,peer)|{
                    let id=device_id(self.target(),&peer.platform,&peer.fingerprint,&peer.support_id);
                    let d=Device::from(peer);
                    (index,json!({"deviceId":id,"name":d.name,"platform":peer.platform,"lan":peer.host.parse::<std::net::IpAddr>().is_ok()}))
                }).collect();
            if request.command.operation == "local.devices" {
                request.ok(
                    json!({"devices":peers.into_iter().map(|(_,data)|data).collect::<Vec<_>>()}),
                );
                continue;
            }
            let matches = peers
                .iter()
                .filter(|(_, v)| v["deviceId"] == request.command.device_id)
                .collect::<Vec<_>>();
            if matches.len() != 1 {
                request.fail(
                    "device_unavailable",
                    "That device is no longer available. Check local_devices again.",
                );
                continue;
            }
            if self.view.status.connected
                || self.view.status.connecting
                || self.view.status.ending
                || self.installed_busy
                || !crate::presence::active_user()
                || revision != self.local.selection_revision
                || generation != self.local.generation
                || self.closing
                || self.view.modal
                || self.view.device_modal()
                || self.view.phone_modal()
            {
                request.fail(
                    "local_busy",
                    "The desktop changed during discovery. Check local_status again.",
                );
                continue;
            }
            self.show_window();
            self.view.set_page(Page::Connection);
            self.peers = rows.clone();
            self.view
                .roster
                .replace(rows.iter().map(Device::from).collect(), None);
            self.view.roster.select(matches[0].0);
            self.remember();
            self.local.connect = Some(request);
            self.connect_selected();
            if !self.view.status.connecting
                && let Some(request) = self.local.connect.take()
            {
                request.fail("local_busy", "The desktop could not start this connection.");
            }
        }
    }
    pub fn completed_pair(&mut self) {
        if let Some(request) = self.local.connect.take() {
            if request.cancelled() {
                if self.playback.is_some() {
                    self.end_session()
                }
            } else if self.view.status.connected && !self.view.status.ending {
                request.ok(self.local_state())
            } else {
                request.fail(
                    "connection_failed",
                    if self.view.status.message.is_empty() {
                        "The connection could not be established.".to_string()
                    } else {
                        self.view.status.message.clone()
                    },
                )
            }
        }
    }
    pub fn completed_end(&mut self, ok: bool) {
        if let Some(request) = self.local.ending.take() {
            if ok {
                request.ok(self.local_state())
            } else {
                request.fail(
                    "end_unconfirmed",
                    "Could not confirm termination. Check local_status again.",
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pairing_keeps_the_selected_identity_when_an_invitation_rotates() {
        let mut peer = Peer {
            platform: "windows".into(),
            fingerprint: "AB".repeat(32),
            support_id: "first".into(),
            ..Default::default()
        };
        let id = device_id(
            "desktop",
            &peer.platform,
            &peer.fingerprint,
            &peer.support_id,
        );
        let selected = peer.clone();
        peer.support_id = "new".into();
        peer.fingerprint.make_ascii_lowercase();
        assert!(requested_peer("desktop", &id, &selected, &peer));
        assert!(!requested_peer("different", &id, &selected, &peer));
        peer.platform = "android".into();
        assert!(!requested_peer("desktop", &id, &selected, &peer));
        peer.platform = selected.platform.clone();
        peer.fingerprint = "CD".repeat(32);
        assert!(!requested_peer("desktop", &id, &selected, &peer));
    }

    #[test]
    fn video_source_does_not_infer_a_login_from_an_empty_picture() {
        assert_eq!(video_source(&json!({})), "unknown");
        assert_eq!(video_source(&json!({"signedOut":true})), "sign_in");
        assert_eq!(video_source(&json!({"signedOut":false})), "windows");
        assert_eq!(
            video_source(&json!({"desktopReady":false,"signedOut":true})),
            "changing"
        );
        assert_eq!(video_source(&json!({"platform":"android"})), "android");
    }
}
