//! Bound viewer lease. The initiating application owns the explicit session end.
//! No permission, update or maintenance action is implied by connecting.
use super::{
    Controller, Peer, denied,
    enrollment::binary,
    invalid, is_hex, pairing,
    relay::expired,
    transport::{Channel, Route},
    wire,
};
use serde_json::{Value, json};
use std::{
    io,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    runtime::Runtime,
    sync::{Mutex, Notify, broadcast, watch},
    task::AbortHandle,
    time::{Instant, sleep, timeout},
};
use zeroize::Zeroizing;

pub(super) mod clipboard;
pub(super) mod files;
pub(super) mod grant;
pub(super) mod input;
pub(super) mod power;

// Older Windows agents omit this field. A malformed generation must never
// turn a desktop-bound grant into a generation-zero grant.
pub(super) fn desktop_generation(report: &Value) -> io::Result<i64> {
    match report.get("desktopGeneration") {
        None => Ok(0),
        Some(value) => value
            .as_i64()
            .filter(|v| *v >= 0)
            .ok_or_else(|| invalid("Invalid desktop generation.")),
    }
}

/// Feature advertisements supplement, and never replace, grant and desktop
/// checks. Older peers omit these fields. A malformed explicit flag fails closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ToolAvailability {
    pub files: bool,
    pub maintenance: bool,
    pub power: bool,
    pub restart_only: bool,
    pub automatic_wan: bool,
    scripted_input: bool,
    lock_screen: bool,
}

impl ToolAvailability {
    pub fn from_heartbeat(report: &Value) -> Self {
        let enabled = |field: &str| report.get(field).is_none_or(|value| value == true);
        Self {
            files: enabled("filesAvailable"),
            maintenance: enabled("maintenanceAvailable"),
            power: enabled("powerAvailable"),
            restart_only: report["restartOnly"] == true,
            automatic_wan: enabled("automaticWanAvailable"),
            scripted_input: enabled("scriptedInputAvailable"),
            lock_screen: enabled("canLockScreen"),
        }
    }

    pub fn diagnostic(self, operation: &str) -> bool {
        match operation {
            "files" | "file.info" => self.files,
            "maintenance.verifyRD" => self.maintenance,
            _ => true,
        }
    }

    // Older receivers can still advertise operations outside the Windows client's scope.
    pub(crate) fn require_remote_request(operation: &str, args: &Value) -> io::Result<()> {
        let message = match operation {
            "start" | "stop" | "restart" => "Remote application control is unavailable.",
            "command" | "maintenance.session" | "maintenance.elevated" | "maintenance.command" => {
                "Remote commands are unavailable."
            }
            "debug.attach" | "debug.dump" => "Remote process debugging is unavailable.",
            "install" => "Remote software installation is unavailable.",
            "power.issue"
                if args.get("oneTimeLogin").is_none_or(|v| v == false)
                    && args["password"].is_null() =>
            {
                return Ok(());
            }
            "power.validateLogin" | "power.issue" => "Automatic Windows sign-in is unavailable.",
            _ => return Ok(()),
        };
        Err(io::Error::new(io::ErrorKind::Unsupported, message))
    }

    /// Apply the viewer's desktop restrictions to standalone Windows grants too.
    pub fn require_saved_desktop(heartbeat: &Value, operation: &str) -> io::Result<()> {
        let generation = desktop_generation(heartbeat)?;
        if heartbeat
            .get("desktopReady")
            .map_or(generation > 0, |v| v != true)
            || heartbeat.get("signedOut").is_some_and(|v| v != false)
        {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if heartbeat.get("screenShareOnly").is_some_and(|v| v != false)
            && !matches!(operation, "screenshot" | "Screenshot" | "Stream")
        {
            return Err(denied());
        }
        Self::from_heartbeat(heartbeat).require(operation)
    }

    /// Honor explicit receiver limits before sending a saved-session operation.
    pub fn require(self, operation: &str) -> io::Result<()> {
        Self::require_remote_request(operation, &Value::Null)?;
        let message = match operation {
            "ui.click" | "ui.text" | "ui.key" | "ui.mouse" if !self.scripted_input => {
                "This receiver supports live viewer input only."
            }
            "screen.lock" if !self.lock_screen => "Remote screen locking is unavailable.",
            "power.preflight" | "power.issue" if !self.power => {
                "This receiver does not offer remote power control."
            }
            "maintenance.verifyRD" if !self.maintenance => {
                "RD verification is unavailable in this session."
            }
            op if !self.files
                && (matches!(op, "files" | "upload" | "download")
                    || op.starts_with("file.")
                    || op.starts_with("upload.")) =>
            {
                "File access is unavailable in this session."
            }
            _ => return Ok(()),
        };
        Err(io::Error::new(io::ErrorKind::Unsupported, message))
    }
}

impl Default for ToolAvailability {
    fn default() -> Self {
        Self::from_heartbeat(&Value::Null)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Desktop {
    pub generation: i64,
    pub ready: bool,
    pub sign_in: bool,
    pub follows: bool,
    pub restricted: bool,
    pub android: bool,
    pub report: Value,
}

impl Desktop {
    fn allow_wan_offer(&self, relay: bool, enabled: bool) -> bool {
        relay
            && enabled
            && self.ready
            && !self.sign_in
            && ToolAvailability::from_heartbeat(&self.report).automatic_wan
    }

    fn same_session(&self, next: &Self) -> bool {
        self.android == next.android
            && self.report["session"]["startedUtc"] == next.report["session"]["startedUtc"]
    }

    pub fn require_tools(&self) -> io::Result<()> {
        if !self.ready {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Windows is switching desktops.",
            ));
        }
        if self.android || self.sign_in || self.restricted {
            return Err(denied());
        }
        Ok(())
    }

    pub fn same(&self, next: &Self) -> bool {
        self.ready
            && next.ready
            && self.generation == next.generation
            && self.sign_in == next.sign_in
            && self.same_session(next)
            && self.restricted == next.restricted
            && self.report["processId"] == next.report["processId"]
    }

    fn can_refresh_after(&self, prior: &Self, displayed: Option<i64>) -> bool {
        displayed == Some(self.generation)
            && self.same(prior)
            && (self.require_tools().is_ok()
                || (self.sign_in
                    && !self.android
                    && self.follows
                    && prior.follows
                    && self.generation > 0))
    }

    fn parse(data: Value, android: bool, binary: &str) -> io::Result<Self> {
        if !matches!(
            (data.get("platform").and_then(Value::as_str), android),
            (Some("android"), true) | (Some("windows") | None, false)
        ) {
            return Err(denied());
        }
        let session = &data["session"];
        if session["connected"] != true {
            return Err(wire::ended());
        }
        let ready = match session.get("ready") {
            Some(value) => *value == true,
            None => !android && session["state"].as_str().unwrap_or("connected") == "connected",
        };
        if !ready {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                if session["state"] == "synchronizing" && data["binaryMatched"] == false {
                    "This device requires an update. The private trial cannot synchronize other PCs."
                } else {
                    "The remote support session is not ready."
                },
            ));
        }
        if let Some(sent) = data.get("controllerBinarySha256")
            && sent != binary
        {
            return Err(denied());
        }
        let generation = desktop_generation(&data)?;
        if ["desktopReady", "signedOut", "screenShareOnly"]
            .iter()
            .any(|key| data.get(*key).is_some_and(|v| !v.is_boolean()))
        {
            return Err(invalid("Invalid desktop state."));
        }
        Ok(Self {
            generation,
            ready: data["desktopReady"].as_bool().unwrap_or(generation == 0),
            sign_in: data["signedOut"] == true,
            follows: generation > 0 && data["followDesktop"] == true && !android,
            restricted: android || data["screenShareOnly"] == true,
            android,
            report: data,
        })
    }
}

struct Link {
    tls: Option<Channel>,
    label: String,
}

/// Local correlation IDs for support reports. Neither identifier is a grant.
#[derive(Clone, Default)]
pub struct TransportInfo {
    pub screen_route: String,
    pub screen: String,
    pub heartbeat: String,
    heartbeat_route: String,
    screen_live: bool,
}

impl TransportInfo {
    fn current_route(&self) -> &str {
        if self.screen_live && !self.screen_route.is_empty() {
            &self.screen_route
        } else {
            &self.heartbeat_route
        }
    }
}

pub(super) struct State {
    pub route: Route,
    contact_start: String,
    token: Zeroizing<String>,
    heartbeat: Mutex<Link>,
    pub desktop: watch::Sender<Desktop>,
    viewer: input::Viewer,
    pub label: RwLock<String>,
    pub transports: RwLock<TransportInfo>,
    pub poll: Notify,
    recovered: broadcast::Sender<Desktop>,
    reconnecting: AtomicBool,
    power_pending: AtomicBool,
    manual_return: std::sync::Mutex<Option<power::ManualReturn>>,
    pub ending: AtomicBool,
    reason: std::sync::OnceLock<io::Error>,
    // Only the visible owner can publish this grant or close the session.
    deadline: Option<Instant>,
    publication: std::sync::Mutex<Option<grant::Published>>,
}

struct Lease {
    state: Arc<State>,
    worker: AbortHandle,
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.state.forget();
        self.worker.abort();
    }
}

#[derive(Clone)]
pub struct Session {
    lease: Arc<Lease>,
    file_scope: Option<Arc<Desktop>>,
    pub(super) runtime: Arc<Runtime>,
}

fn active_session() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "The support session has ended.",
    )
}

fn transient(e: &io::Error) -> bool {
    wire::remote_error_code(e).is_none()
        && matches!(
            e.kind(),
            io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionRefused
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::NetworkUnreachable
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::NetworkDown
                | io::ErrorKind::TimedOut
        )
}

fn waiting_for_boot(error: &io::Error) -> bool {
    transient(error)
        || error.kind() == io::ErrorKind::NotConnected && wire::remote_error_code(error).is_none()
}

// Only a good heartbeat renews the receiver's disconnect grace.
fn heartbeat_deadline(last_good: Instant, android: bool) -> Instant {
    last_good + Duration::from_secs(if android { 30 } else { 15 + 10 * 60 })
}

fn heartbeat_delay(desktop: &Desktop, interrupted: bool) -> Duration {
    // A silent peer is not a desktop transition. Don't poll it at capture speed.
    match desktop {
        Desktop { generation: 0, .. } if interrupted => Duration::from_secs(5),
        _ if interrupted => Duration::from_secs(1),
        Desktop { ready: false, .. } => Duration::from_millis(80),
        Desktop { follows: true, .. } => Duration::from_secs(1),
        _ => Duration::from_secs(5),
    }
}

impl Controller {
    pub fn connect(&self, peer: &Peer) -> io::Result<Session> {
        self.connect_cancelable(peer, &AtomicBool::new(false))
    }

    pub fn connect_cancelable(&self, peer: &Peer, cancel: &AtomicBool) -> io::Result<Session> {
        if !peer.online {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Select an online approved device.",
            ));
        }
        self.connect_selected(peer, cancel)
    }

    /// The visible Retry button can be pressed while the list still shows
    /// cached rows. Only the identity is a selection. The address, invitation
    /// and approval all have to come from the new discovery below.
    pub fn connect_selected(&self, peer: &Peer, cancel: &AtomicBool) -> io::Result<Session> {
        self.connect_with(peer, None, cancel)
    }

    /// Rediscover the same approved PC on every attempt. Never carry a grant
    /// across a reboot or retry a refusal from the receiver.
    pub fn connect_returning_pc(&self, peer: &Peer, cancel: &AtomicBool) -> io::Result<Session> {
        if self.lan_only() || peer.platform != "windows" || !is_hex(&peer.fingerprint, 64) {
            return Err(denied());
        }
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if !self.may_manage(peer) {
                return Err(denied());
            }
            match self.connect_selected(peer, cancel) {
                Err(e) if waiting_for_boot(&e) => {
                    self.runtime.block_on(async {
                        tokio::select! {
                            _ = cancelled(cancel) => (),
                            _ = sleep(Duration::from_secs(4)) => (),
                        }
                    });
                }
                result => return result,
            }
        }
    }

    /// Only the visible LAN controller supplies a code. Never use a private
    /// grant for a LAN-only profile or copy the code into a ticket or file.
    pub fn connect_lan(&self, peer: &Peer, code: &str, cancel: &AtomicBool) -> io::Result<Session> {
        self.connect_with(peer, Some(code), cancel)
    }

    fn connect_with(
        &self,
        peer: &Peer,
        code: Option<&str>,
        cancel: &AtomicBool,
    ) -> io::Result<Session> {
        if self.lan_only() != code.is_some()
            || code.is_some_and(|s| s.len() != 6 || !s.bytes().all(|d| d.is_ascii_digit()))
        {
            return Err(denied());
        }
        self.network.check()?;
        let manual = self.lan_only() && peer.fingerprint.is_empty();
        if !manual
            && (!is_hex(&peer.fingerprint, 64)
                || !matches!(peer.platform.as_str(), "android" | "windows"))
        {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Select an online approved device.",
            ));
        }
        let binary = binary()?;
        // Ending a session rotates its invitation, even for a LAN peer. Match
        // only the same approved identity and platform, never a reused address.
        let fresh = self.runtime.block_on(async {
            tokio::select! {
                biased;
                _=cancelled(cancel) => Err(io::ErrorKind::Interrupted.into()),
                reply=async {
                    if self.lan_only() {
                        super::discovery::lan_target(&self.network, peer).await
                    } else {
                        let rows = super::discovery::presence(&self.network).await?.0;
                        super::discovery::rebind(peer, rows)
                    }
                } => reply,
            }
        })?;
        let route = if self.lan_only() {
            Route::from_lan_selection(self.network.clone(), fresh)?
        } else {
            if !self.may_manage(&fresh) {
                return Err(denied());
            }
            let mut route = Route::new(self.network.clone(), fresh);
            route.failures = self.failures.clone();
            route
        };
        let peer = &route.peer;
        let android = peer.platform == "android";
        let machine =
            std::env::var("COMPUTERNAME").map_err(|_| invalid("Missing Windows computer name."))?;
        let limit = Duration::from_secs(if android { 60 } else { 30 });
        let (token, label) = self.runtime.block_on(async {
            let begin = async {
                let (mut client, label) = route.open(false).await?;
                let ticket;
                let credential = if let Some(code) = code {
                    pairing::Credential::Code(code)
                } else {
                    ticket = self.network.ticket(Some(&peer.fingerprint)).await?;
                    pairing::Credential::Ticket(&ticket)
                };
                let token =
                    pairing::pair(&mut client, credential, &peer.fingerprint, binary, &machine)
                        .await?;
                Ok((token, label))
            };
            tokio::select! {
                biased;
                _=cancelled(cancel) => Err(io::ErrorKind::Interrupted.into()),
                e=route.watch() => Err(e),
                pair=timeout(limit,begin) => pair.map_err(expired)?,
            }
        })?;
        let session = self.activate(route, token, label, None, cancel)?;
        if !self.lan_only() {
            session.state().record_contact(true);
        }
        Ok(session)
    }

    fn activate(
        &self,
        route: Route,
        token: Zeroizing<String>,
        label: &str,
        deadline: Option<Instant>,
        cancel: &AtomicBool,
    ) -> io::Result<Session> {
        let android = route.peer.platform == "android";
        let initial = Desktop {
            generation: 0,
            ready: false,
            sign_in: false,
            follows: false,
            restricted: true,
            android,
            report: Value::Null,
        };
        let state = Arc::new(State {
            route,
            contact_start: super::discovery::now(),
            token,
            heartbeat: Mutex::new(Link {
                tls: None,
                label: label.to_owned(),
            }),
            desktop: watch::channel(initial).0,
            viewer: input::Viewer::default(),
            label: RwLock::new(label.into()),
            transports: RwLock::default(),
            poll: Notify::new(),
            recovered: broadcast::channel(1).0,
            reconnecting: AtomicBool::new(false),
            power_pending: AtomicBool::new(false),
            manual_return: Default::default(),
            ending: AtomicBool::new(false),
            reason: std::sync::OnceLock::new(),
            deadline,
            publication: std::sync::Mutex::new(None),
        });
        // Only a fully confirmed new grant can be ended on a failed readiness check.
        let result = self.runtime.block_on(state.beat());
        if result.is_err() || cancel.load(Ordering::Acquire) {
            if deadline.is_none() {
                let _ = self.runtime.block_on(state.close());
            }
            result?;
            return Err(io::ErrorKind::Interrupted.into());
        }
        let owner = state.clone();
        let task = self.runtime.spawn(async move {
            let error = if let Some(expires) = deadline {
                // Attached CLI readers must not prolong the owner's session.
                tokio::time::sleep_until(expires).await;
                io::ErrorKind::TimedOut.into()
            } else {
                tokio::select! {
                    e=owner.route.watch()=>e,
                    e=owner.maintain()=>e,
                }
            };
            let _ = owner.reason.set(error);
            owner.viewer.stop();
            owner.forget();
            owner.heartbeat.lock().await.tls.take();
        });
        Ok(Session {
            lease: Arc::new(Lease {
                state,
                worker: task.abort_handle(),
            }),
            runtime: self.runtime.clone(),
            file_scope: None,
        })
    }
}

pub(super) async fn cancelled(flag: &AtomicBool) {
    while !flag.load(Ordering::Acquire) {
        sleep(Duration::from_millis(40)).await;
    }
}

impl State {
    fn record_contact(&self, first: bool) {
        if self.deadline.is_some() {
            return;
        }
        let route = self
            .transports
            .read()
            .map(|info| info.current_route().to_owned())
            .unwrap_or_default();
        let _ = super::discovery::contact(
            &self.route.network,
            &self.route.peer,
            &route,
            &self.contact_start,
            first,
        );
    }

    pub fn require_owner(&self) -> io::Result<()> {
        self.check()?;
        if self.deadline.is_some() {
            return Err(denied());
        }
        Ok(())
    }

    pub fn budget(&self, duration: Duration) -> Duration {
        self.deadline.map_or(duration, |d| {
            duration.min(d.saturating_duration_since(Instant::now()))
        })
    }

    pub fn current(&self, expected: &Desktop) -> io::Result<()> {
        self.check()?;
        if !expected.same(&self.desktop.borrow()) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    pub async fn lost(&self, desktop: &Desktop) -> io::Error {
        let mut status = self.desktop.subscribe();
        loop {
            if let Err(e) = self.current(desktop) {
                return e;
            }
            tokio::select! {
                _=sleep(Duration::from_millis(100)) => (),
                _=status.changed() => (),
            }
        }
    }

    pub fn check(&self) -> io::Result<()> {
        if self.deadline.is_some_and(|d| d <= Instant::now()) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if self.ending.load(Ordering::Acquire) {
            return Err(active_session());
        }
        if let Some(reason) = self.reason.get() {
            return Err(wire::repeat_error(reason));
        }
        Ok(())
    }

    pub fn request(
        &self,
        operation: &'static str,
        args: Value,
        seconds: u32,
    ) -> io::Result<wire::Request<'_>> {
        Ok(wire::Request::new(
            operation,
            &self.token,
            binary()?,
            args,
            seconds,
        ))
    }

    pub fn set_route(&self, value: &str) {
        if let Ok(mut route) = self.label.write() {
            value.clone_into(&mut route);
        }
    }

    // Only the visible owner may ask the paired receiver for its routes.
    // The operation is also allowed during sign-in, independent of tools.
    pub async fn prefer_advertised(&self) -> io::Result<()> {
        self.require_owner()?;
        let desktop = self.desktop.borrow().clone();
        let relay = match self.label.read().map_err(|_| denied())?.as_str() {
            "Relay" => true,
            "Direct WAN" => false,
            _ => return Ok(()),
        };
        if !desktop.ready || self.route.peer.support_id.is_empty() || !self.route.advertised_due() {
            return Ok(());
        }
        // Request only existing addresses. Android can advertise its direct
        // address without offering a reverse connection.
        let accept_wan = desktop.allow_wan_offer(relay, self.route.automatic_wan_enabled());
        let probe = async {
            let data = self
                .exchange(
                    &desktop,
                    "connection.candidates",
                    json!({"automaticWan":false}),
                    10,
                )
                .await?;
            let mut status = self.request("status", json!({}), 5)?;
            status.desktop_generation = desktop.generation;
            self.route
                .prefer_candidates(&data, &status, accept_wan)
                .await
        };
        tokio::select! {
            biased;
            _ = self.lost(&desktop) => (),
            result = timeout(Duration::from_secs(15), probe) => {
                if let Ok(Err(e)) = result
                    && (e.kind() == io::ErrorKind::PermissionDenied
                        || matches!(wire::remote_error_code(&e), Some("session_ended" | "device_shutting_down"))) {
                    return Err(e);
                }
            }
        }
        self.check()
    }

    async fn beat(&self) -> io::Result<Value> {
        self.check()?;
        timeout(self.budget(Duration::from_secs(20)), async {
            self.route.require().await?;
            let mut link = self.heartbeat.lock().await;
            self.check()?;
            if self.power_pending.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let (mut client, open) = if let Some(channel) = link.tls.take() {
                (channel, false)
            } else {
                let (tls, label) = self.route.open(false).await?;
                link.label = label.into();
                if self.deadline.is_some() {
                    self.set_route(label);
                }
                (tls, true)
            };
            let args = if open && self.deadline.is_none() {
                json!({"keepAlive":true})
            } else {
                json!({})
            };
            let request = self.request("session.heartbeat", args, 5)?;
            wire::send(&mut client, &request).await?;
            let data = wire::reply(&mut client, &request.id).await?;
            let next = Desktop::parse(
                data.clone(),
                self.route.peer.platform == "android",
                binary()?,
            )?;
            self.check()?;
            {
                let previous = self.desktop.borrow();
                if !previous.report.is_null() && !previous.same_session(&next) {
                    return Err(wire::ended());
                }
                self.viewer.observe(&previous, &next);
            }
            let handoff = self.manual_return.lock().map_err(|_| denied())?.clone();
            if let Some(pending) = handoff {
                self.finish_manual_return(&next, pending).await?;
            }
            let persistent = data["persistent"] == true && self.deadline.is_none();
            if open && let Ok(mut info) = self.transports.write() {
                info.heartbeat_route.clone_from(&link.label);
                if persistent {
                    info.heartbeat = uuid::Uuid::new_v4().simple().to_string();
                }
            }
            if persistent {
                link.tls = Some(client);
            }
            self.desktop.send_replace(next);
            Ok(data)
        })
        .await
        .map_err(expired)?
    }

    async fn maintain(&self) -> io::Error {
        let android = self.route.peer.platform == "android";
        let mut last_good = Instant::now();
        let mut last_saved = last_good;
        let mut interrupted = None;
        loop {
            // A confirmed power operation owns its own countdown, cancellation
            // and return deadline. The independent route watcher stays live.
            if self.power_pending.load(Ordering::Acquire) {
                self.poll.notified().await;
                last_good = Instant::now();
                continue;
            }
            let delay = heartbeat_delay(&self.desktop.borrow(), interrupted.is_some());
            // Bound both the wait and any outstanding 20-second heartbeat.
            // The independent authorization watcher remains terminal.
            let result = tokio::select! {
                biased;
                _ = tokio::time::sleep_until(heartbeat_deadline(last_good, android)) =>
                    return io::ErrorKind::TimedOut.into(),
                result = async {
                    tokio::select! {
                        _ = sleep(delay) => (),
                        _ = self.poll.notified(), if interrupted.is_none() => (),
                    }
                    self.beat().await
                } => result,
            };
            if self.power_pending.load(Ordering::Acquire) {
                continue;
            }
            match result {
                Ok(_) => {
                    last_good = Instant::now();
                    if let Some(before) = interrupted.take() {
                        self.reconnecting.store(false, Ordering::Release);
                        // Only an already-open viewer sees this event. Nothing
                        // is retained for a future stream or another session.
                        let _ = self.recovered.send(before);
                    }
                    if last_saved.elapsed() >= Duration::from_secs(300) {
                        last_saved = last_good;
                        tokio::task::block_in_place(|| self.record_contact(false));
                    }
                }
                Err(e) if transient(&e) || self.retry_manual_return(&e) => {
                    self.reconnecting.store(true, Ordering::Release);
                    interrupted.get_or_insert_with(|| self.desktop.borrow().clone());
                    self.viewer.reset(None, false);
                    self.desktop.send_modify(|current| {
                        current.ready = false;
                        current.report["desktopReady"] = json!(false);
                        current.report["inputAllowed"] = json!(false);
                    });
                }
                Err(e) => return e,
            }
        }
    }

    // The existing video socket can keep reporting unchanged pixels after
    // heartbeat loss. Request a real capture without reviving the old image.
    pub async fn refresh_recovered_video(
        &self,
        cancel: &AtomicBool,
        displayed: impl Fn() -> Option<i64>,
    ) -> io::Result<()> {
        let mut events = self.recovered.subscribe();
        loop {
            let before = match events.recv().await {
                Ok(before) => before,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return Err(active_session()),
            };
            if cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            self.require_owner()?;
            if self
                .desktop
                .borrow()
                .can_refresh_after(&before, displayed())
            {
                tokio::select! {
                    biased;
                    _ = self.lost(&before) => (),
                    _ = timeout(Duration::from_secs(5), self.request_sample(&before)) => (),
                }
            }
        }
    }

    // Video refresh is a fixed, generation-bound receiver operation. It
    // returns no image, carries no input, and is never exposed as a tool.
    async fn request_sample(&self, desktop: &Desktop) -> io::Result<Value> {
        self.require_owner()?;
        if !self
            .desktop
            .borrow()
            .can_refresh_after(desktop, Some(desktop.generation))
        {
            return Err(denied());
        }
        self.exchange(desktop, "screen.refresh", json!({}), 2).await
    }

    async fn read(&self, operation: &'static str, args: Value, seconds: u32) -> io::Result<Value> {
        self.check()?;
        let desktop = self.desktop.borrow().clone();
        self.on_desktop(&desktop, operation, args, seconds).await
    }

    async fn on_desktop(
        &self,
        desktop: &Desktop,
        operation: &'static str,
        args: Value,
        seconds: u32,
    ) -> io::Result<Value> {
        self.current(desktop)?;
        if !desktop.ready {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Windows is switching desktops.",
            ));
        }
        if desktop.android {
            return Err(denied());
        }
        if !matches!(operation, "status" | "monitors") {
            desktop.require_tools()?;
            if !ToolAvailability::from_heartbeat(&self.desktop.borrow().report)
                .diagnostic(operation)
            {
                return Err(io::ErrorKind::Unsupported.into());
            }
        }
        self.exchange(desktop, operation, args, seconds).await
    }

    async fn exchange(
        &self,
        desktop: &Desktop,
        operation: &'static str,
        args: Value,
        seconds: u32,
    ) -> io::Result<Value> {
        timeout(
            self.budget(Duration::from_secs(u64::from(seconds) + 15)),
            async {
                let (mut tls, label) = self.route.open(false).await?;
                if self.deadline.is_some() {
                    self.set_route(label);
                }
                self.current(desktop)?;
                let mut request = self.request(operation, args, seconds)?;
                request.desktop_generation = desktop.generation;
                wire::send(&mut tls, &request).await?;
                let data = wire::reply(&mut tls, &request.id).await?;
                self.current(desktop)?;
                Ok(data)
            },
        )
        .await
        .map_err(expired)?
    }

    async fn close(&self) -> io::Result<()> {
        if self.ending.swap(true, Ordering::AcqRel) {
            return Err(active_session());
        }
        self.forget();
        self.viewer.stop();
        self.heartbeat.lock().await.tls.take();
        timeout(Duration::from_secs(50), async {
            // End is idempotent and bound to this token and request ID only.
            // A receiver can be between listeners during a desktop handoff.
            let request = self.request("session.end", json!({}), 35)?;
            let data = loop {
                let result = async {
                    let (mut stream, _) = self.route.open(false).await?;
                    wire::send(&mut stream, &request).await?;
                    wire::reply(&mut stream, &request.id).await
                }
                .await;
                match result {
                    Err(e) if transient(&e) => sleep(Duration::from_millis(500)).await,
                    other => break other?,
                }
            };
            if data["ended"] != true && !self.desktop.borrow().android {
                return Err(invalid("Remote session end was not confirmed."));
            }
            Ok(())
        })
        .await
        .map_err(expired)?
    }
}

impl Session {
    pub fn peer(&self) -> &Peer {
        &self.state().route.peer
    }

    pub(super) fn state(&self) -> &State {
        &self.lease.state
    }

    pub fn route(&self) -> String {
        self.state()
            .label
            .read()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn transport_info(&self) -> TransportInfo {
        let state = self.state();
        let mut info = state
            .transports
            .read()
            .map(|v| v.clone())
            .unwrap_or_default();
        // A sample must never wait for the in-flight heartbeat's network I/O.
        if state
            .heartbeat
            .try_lock()
            .is_ok_and(|link| link.tls.is_none())
        {
            info.heartbeat.clear();
        }
        info
    }

    /// Connection details and history follow fresh video, then the last
    /// confirmed heartbeat. Opening a diagnostic socket changes neither.
    pub fn sync_display_route(&self, live: bool, label: &mut String) -> bool {
        let Ok(mut info) = self.state().transports.write() else {
            return false;
        };
        info.screen_live = live;
        if info.current_route() == label {
            return false;
        }
        info.current_route().clone_into(label);
        true
    }

    pub fn heartbeat(&self) -> io::Result<Value> {
        self.runtime.block_on(self.state().beat())
    }

    /// A valid heartbeat can report a locked or transitioning Windows desktop.
    /// Only a loss of contact puts the connection itself into recovery.
    pub fn reconnecting(&self) -> bool {
        self.state().reconnecting.load(Ordering::Acquire)
    }

    /// Do not reopen an interrupted video socket until the owner's existing
    /// heartbeat confirms a ready desktop. This never initiates a heartbeat.
    pub fn video_retry_ready(&self) -> bool {
        self.state().require_owner().is_ok()
            && !self.state().power_pending.load(Ordering::Acquire)
            && !self.reconnecting()
            && self.state().desktop.borrow().ready
    }

    pub fn latest_heartbeat(&self) -> io::Result<Value> {
        self.state().check()?;
        Ok(self.state().desktop.borrow().report.clone())
    }

    pub fn status(&self) -> io::Result<Value> {
        if let Some(scope) = self.file_scope.as_deref() {
            return self
                .runtime
                .block_on(self.state().on_desktop(scope, "status", json!({}), 15));
        }
        if self.state().route.peer.platform == "android" {
            self.heartbeat()
        } else {
            self.runtime
                .block_on(self.state().read("status", json!({}), 15))
        }
    }

    pub fn monitors(&self) -> io::Result<Value> {
        self.runtime
            .block_on(self.state().read("monitors", json!({}), 15))
    }

    /// One snapshot of the already shared desktop. No sign-in surface, input
    /// capability, new connection grant or retry across a session change.
    pub fn screenshot(
        &self,
        target: &str,
        monitor: i32,
        width: u32,
        quality: u8,
    ) -> io::Result<Value> {
        if monitor < -1 || !(320..=3840).contains(&width) || !(1..=100).contains(&quality) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.target_id()? != target || self.state().deadline.is_none() {
            return Err(denied());
        }
        let state = self.state();
        let d = state.desktop.borrow().clone();
        state.current(&d)?;
        if d.sign_in || !d.ready {
            return Err(denied());
        }
        let args = if d.android {
            // The phone's existing screen projection checks its active
            // sharing permission again before returning the frame.
            json!({})
        } else {
            d.require_tools()?;
            json!({"monitor":monitor,"maxWidth":width,"quality":quality})
        };
        let result = self
            .runtime
            .block_on(state.exchange(&d, "screenshot", args, 30))?;
        self.heartbeat()?;
        state.current(&d)?;
        crate::Geometry::read(&result["geometry"])?;
        Ok(result)
    }

    pub fn system(&self) -> io::Result<Value> {
        self.runtime
            .block_on(self.state().read("system", json!({}), 30))
    }

    pub fn processes(&self) -> io::Result<Value> {
        self.runtime
            .block_on(self.state().read("processes", json!({}), 30))
    }

    pub fn process_info(&self, pid: u32) -> io::Result<Value> {
        if !(1..=i32::MAX as u32).contains(&pid) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.runtime
            .block_on(self.state().read("process.info", json!({"pid":pid}), 30))
    }

    fn diagnostic(&self, operation: &'static str, data: Value) -> io::Result<Value> {
        // These are viewer diagnostics. The attached CLI has a shorter allowlist.
        self.state().require_owner()?;
        self.runtime
            .block_on(self.state().read(operation, data, 60))
    }

    pub fn network(&self) -> io::Result<Value> {
        self.diagnostic("network", json!({}))
    }
    pub fn services(&self) -> io::Result<Value> {
        self.diagnostic("services", json!({}))
    }
    pub fn maintenance_status(&self) -> io::Result<Value> {
        self.diagnostic("maintenance.status", json!({}))
    }
    pub fn verify_installation(&self) -> io::Result<Value> {
        self.diagnostic("maintenance.verifyRD", json!({}))
    }
    pub fn history(&self) -> io::Result<Value> {
        self.diagnostic("history", json!({}))
    }
    pub fn events(&self, log: &str, count: u32) -> io::Result<Value> {
        if !matches!(log, "Application" | "System") || !(1..=100).contains(&count) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.diagnostic("events", json!({"log":log,"count":count}))
    }
    pub fn windows(&self, pid: u32) -> io::Result<Value> {
        if pid > i32::MAX as u32 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.diagnostic("windows", json!({"pid":pid}))
    }

    pub fn end(&self) -> io::Result<()> {
        if self.state().deadline.is_some() {
            return Err(denied());
        }
        self.lease.worker.abort();
        self.runtime.block_on(self.state().close())?;
        self.state().record_contact(false);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_live_picture_takes_precedence_over_the_last_heartbeat_route() {
        let mut info = TransportInfo {
            heartbeat_route: "Relay".into(),
            screen_route: "Direct LAN".into(),
            ..Default::default()
        };
        assert_eq!(info.current_route(), "Relay");
        info.screen_live = true;
        info.heartbeat_route = "Direct WAN".into();
        assert_eq!(info.current_route(), "Direct LAN");
        info.screen_live = false;
        assert_eq!(info.current_route(), "Direct WAN");
    }
    #[test]
    fn offered_phone_address_needs_an_enabled_relay_session() {
        let mut phone = Desktop::parse(
            json!({
                "platform":"android", "session":{"connected":true,"ready":true}
            }),
            true,
            "",
        )
        .unwrap();
        assert!(phone.allow_wan_offer(true, true));
        assert!(!phone.allow_wan_offer(false, true));
        assert!(!phone.allow_wan_offer(true, false));
        phone.report["automaticWanAvailable"] = false.into();
        assert!(!phone.allow_wan_offer(true, true));
    }

    #[test]
    fn older_receivers_use_existing_checks_and_explicit_tool_denials_win() {
        let legacy = ToolAvailability::from_heartbeat(&json!({"desktopReady":true}));
        assert!(legacy.files && legacy.maintenance && legacy.power);
        assert!(legacy.automatic_wan);
        let advertised = ToolAvailability::from_heartbeat(&json!({
            "userCommands":true, "maintenanceCommandsAvailable":true,
            "debugAvailable":true, "applicationControlAvailable":true
        }));
        for operation in [
            "command",
            "maintenance.session",
            "maintenance.elevated",
            "maintenance.command",
            "install",
            "start",
            "stop",
            "restart",
            "debug.attach",
            "debug.dump",
            "power.validateLogin",
        ] {
            for peer in [legacy, advertised] {
                assert_eq!(
                    peer.require(operation).unwrap_err().kind(),
                    io::ErrorKind::Unsupported
                );
            }
        }
        let power = |args: Value| ToolAvailability::require_remote_request("power.issue", &args);
        assert!(power(json!({"action":"restart","oneTimeLogin":false})).is_ok());
        assert!(power(json!({"oneTimeLogin":true})).is_err());
        assert!(power(json!({"password":"unused"})).is_err());
        let limited = ToolAvailability::from_heartbeat(&json!({
            "filesAvailable":true, "maintenanceAvailable":null, "powerAvailable":false
        }));
        assert!(limited.diagnostic("file.info") && limited.diagnostic("system"));
        assert!(limited.diagnostic("maintenance.status"));
        assert!(!limited.diagnostic("maintenance.verifyRD") && !limited.power);
        let current = ToolAvailability::from_heartbeat(&json!({
            "userCommands":false, "maintenanceCommandsAvailable":false, "debugAvailable":false,
            "automaticWanAvailable":false, "filesAvailable":null, "powerAvailable":false,
            "applicationControlAvailable":false, "scriptedInputAvailable":false, "canLockScreen":false
        }));
        assert!(!current.automatic_wan);
        for op in [
            "power.issue",
            "ui.key",
            "ui.text",
            "ui.click",
            "ui.mouse",
            "screen.lock",
            "upload",
            "file.info",
        ] {
            assert_eq!(
                current.require(op).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
        for op in [
            "maintenance.status",
            "maintenance.verifyRD",
            "system",
            "ui.inspect",
            "ui.input",
            "session.end",
            "power.cancelWait",
        ] {
            assert!(current.require(op).is_ok());
        }
    }

    #[test]
    fn saved_windows_tools_follow_the_current_desktop() {
        let require = ToolAvailability::require_saved_desktop;
        assert!(require(&json!({}), "system").is_ok());
        for state in [
            json!({"signedOut":true}),
            json!({"desktopReady":false}),
            json!({"desktopGeneration":4}),
            json!({"desktopGeneration":-1}),
            json!({"desktopGeneration":"4"}),
            json!({"desktopGeneration":null}),
        ] {
            assert!(require(&state, "screenshot").is_err());
            assert!(require(&state, "system").is_err());
        }
        let share = json!({"desktopGeneration":4,"desktopReady":true,"screenShareOnly":true});
        assert!(require(&share, "screenshot").is_ok());
        assert!(require(&share, "file.info").is_err());
    }

    #[test]
    fn heartbeat_recovery_uses_the_receivers_deadline_and_not_a_capture_loop() {
        let last = Instant::now();
        for (android, seconds, retry) in [(false, 615, 1), (true, 30, 5)] {
            let deadline = heartbeat_deadline(last, android);
            assert_eq!(deadline - last, Duration::from_secs(seconds));
            let recovered = deadline - Duration::from_millis(1);
            assert_eq!(
                heartbeat_deadline(recovered, android) - recovered,
                deadline - last
            );
            let desktop = Desktop::parse(
                json!({
                    "platform": if android { "android" } else { "windows" },
                    "session": {"connected": true, "ready": true},
                    "desktopReady": false, "desktopGeneration": if android { 0 } else { 4 },
                }),
                android,
                "",
            )
            .unwrap();
            assert_eq!(heartbeat_delay(&desktop, true), Duration::from_secs(retry));
            assert_eq!(heartbeat_delay(&desktop, false), Duration::from_millis(80));
        }
    }

    #[test]
    fn boot_wait_never_retries_an_authorization_or_session_failure() {
        assert!(waiting_for_boot(&io::ErrorKind::NotConnected.into()));
        assert!(waiting_for_boot(&io::ErrorKind::ConnectionRefused.into()));
        for error in [
            wire::ended(),
            wire::remote_error(&json!({"error":"access_denied"})),
            denied(),
            invalid("Bad device identity"),
            io::ErrorKind::Interrupted.into(),
        ] {
            assert!(!waiting_for_boot(&error));
        }
    }

    #[test]
    fn heartbeat_recovery_excludes_shutdown_end_and_revocation() {
        for kind in [
            io::ErrorKind::TimedOut,
            io::ErrorKind::NetworkDown,
            io::ErrorKind::NetworkUnreachable,
            io::ErrorKind::HostUnreachable,
            io::ErrorKind::ConnectionAborted,
        ] {
            assert!(transient(&kind.into()));
        }
        for e in [
            wire::shutdown(),
            wire::ended(),
            wire::remote_error(&json!({"error":"access_denied"})),
            denied(),
            invalid("Bad heartbeat"),
        ] {
            assert!(!transient(&e));
        }
    }

    #[test]
    fn recovery_refresh_requires_the_same_previously_displayed_windows_desktop() {
        let old = Desktop::parse(
            json!({
                "session":{"connected":true,"ready":true,"startedUtc":"fixture"},
                "desktopGeneration":4,"desktopReady":true,"processId":12,
            }),
            false,
            "",
        )
        .unwrap();
        assert!(old.can_refresh_after(&old, Some(4)));
        assert!(!old.can_refresh_after(&old, None));
        assert!(!old.can_refresh_after(&old, Some(3)));
        let mut next = old.clone();
        next.report["processId"] = json!(13);
        assert!(!next.can_refresh_after(&old, Some(4)));
        next = old.clone();
        next.generation += 1;
        assert!(!next.can_refresh_after(&old, Some(5)));
        next = old.clone();
        next.report["session"]["startedUtc"] = json!("replacement");
        assert!(!next.can_refresh_after(&old, Some(4)));
        next.sign_in = true;
        next.follows = false;
        assert!(!next.can_refresh_after(&next, Some(4)));
        next.follows = true;
        assert!(next.can_refresh_after(&next, Some(4)));
        assert!(next.require_tools().is_err());
        assert!(!next.can_refresh_after(&old, Some(4)));
        assert!(!next.can_refresh_after(&next, None));
        next.ready = false;
        assert!(!next.can_refresh_after(&next, Some(4)));
    }
    #[test]
    fn android_requires_ready_and_cannot_access_windows_tools() {
        let mut data = json!({"platform":"android","session":{"connected":true,"ready":true,"state":"connected"},
            "persistent":true,"inputAllowed":true,"maintenance":{"active":false}});
        let phone = Desktop::parse(data.clone(), true, "").unwrap();
        assert!(phone.ready && !phone.follows && phone.require_tools().is_err());
        assert!(Desktop::parse(data.clone(), false, "").is_err());
        data["session"].as_object_mut().unwrap().remove("ready");
        assert!(Desktop::parse(data, true, "").is_err());
    }

    #[test]
    fn sign_in_and_switches_invalidate_previous_desktop_permissions() {
        let mut data = json!({"session":{"connected":true,"ready":true},"followDesktop":true,
            "desktopGeneration":4,"desktopReady":true,"signedOut":true,"screenShareOnly":true});
        let sign_in = Desktop::parse(data.clone(), false, "").unwrap();
        assert!(sign_in.ready && sign_in.follows && sign_in.require_tools().is_err());
        data["signedOut"] = false.into();
        data["desktopGeneration"] = 5.into();
        let limited = Desktop::parse(data.clone(), false, "").unwrap();
        assert!(limited.require_tools().is_err() && !sign_in.same(&limited));
        data["screenShareOnly"] = false.into();
        let active = Desktop::parse(data.clone(), false, "").unwrap();
        assert!(active.require_tools().is_ok() && !active.same(&limited));
        assert!(active.same_session(&sign_in));
        let mut replacement = active.clone();
        replacement.report["session"]["startedUtc"] = json!("2026-01-02T03:04:05Z");
        assert!(!active.same_session(&replacement));
        data["desktopReady"] = false.into();
        let pending = Desktop::parse(data, false, "").unwrap();
        assert!(pending.require_tools().is_err() && !active.same(&pending));
    }
    #[test]
    fn readiness_and_binary_equality_are_independent_but_pairing_identity_must_match() {
        let binary = "D".repeat(64);
        let mut report = json!({"session":{"connected":true,"ready":true},"binaryMatched":false,"controllerBinarySha256":binary});
        assert!(Desktop::parse(report.clone(), false, &binary).is_ok());
        assert!(Desktop::parse(report.clone(), false, &"E".repeat(64)).is_err());
        assert!(Desktop::parse(report.clone(), true, &binary).is_err());
        report["session"]["ready"] = false.into();
        report["session"]["state"] = "synchronizing".into();
        assert_eq!(
            Desktop::parse(report, false, &binary).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}
