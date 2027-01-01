//! The registered interactive process owns the session and its TLS keys.
//! The standby worker transfers only encrypted streams. Closing a window,
//! changing users or losing authorization cancels the complete connection.
mod admin;
mod bridge;
mod clipboard;
mod diagnostics;
mod files;
mod history;
mod maintenance;
mod protocol;
mod restart;
mod running;
mod screen;
use super::{Phase, Session, access::AccessLease, private::Profile};
use crate::tls;
pub(crate) use bridge::{Desktop, Forwarder};
use rd_controller::{Controller, pairing::Gate};
use rd_device_proof::Identity;
use rd_local_api::trial::{DesktopAccess, active_user, desktop_access};
use serde_json::{Value, json};
use std::{
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    runtime::{Builder, Runtime},
    sync::{Semaphore, watch},
    time::{sleep, timeout},
};

const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;
const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;
const PORT: u16 = 45832;
const TICKS_AT_UNIX_EPOCH: i64 = 621355968000000000;

pub(super) fn utc() -> i64 {
    TICKS_AT_UNIX_EPOCH + (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 100) as i64
}

fn session_timestamp(ticks: i64) -> io::Result<String> {
    let nanos = (i128::from(ticks) - i128::from(TICKS_AT_UNIX_EPOCH)) * 100;
    let value = time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .map_err(io::Error::other)?
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(io::Error::other)?;
    // The controller includes the literal .NET DateTimeOffset in its session ID.
    Ok(value.replace('Z', "+00:00"))
}

fn runtime() -> io::Result<Runtime> {
    Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("RD receiver")
        .enable_all()
        .build()
}

fn limited<T>(result: Result<io::Result<T>, tokio::time::error::Elapsed>) -> io::Result<T> {
    result.map_err(|_| io::ErrorKind::TimedOut)?
}

struct Grant {
    token_hash: String,
    binary: String,
    controller: Option<String>,
    peer: tls::Controller,
    lease: AccessLease,
    running: Arc<running::Running>,
    synchronized: bool,
    restart: Option<restart::Approval>,
    clipboard: clipboard::Clipboard,
    files: Arc<std::sync::OnceLock<files::Files>>,
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.clipboard.pause();
    }
}

#[derive(Default)]
struct State {
    session: Session,
    last_start: i64,
    gate: Gate,
    grant: Option<Grant>,
}

impl State {
    fn snapshot(&self) -> io::Result<Value> {
        let grant = self.grant.as_ref().ok_or(DENIED)?;
        let session = &self.session;
        let connected = session.lost.is_none();
        let deadline = session.deadline_utc().map(session_timestamp).transpose()?;
        Ok(
            json!({"connected":connected,"hasPaired":true,"disconnectDeadlineUtc":deadline,
            "state":if connected {"connected"} else {"reconnecting"},
            "binaryMatched":session.matched,"startedUtc":session_timestamp(session.started)?,
            "mobileController":grant.peer.mobile().is_some(),"ready":connected}),
        )
    }

    fn reset(&mut self, private: bool) {
        self.session = Session::default();
        self.grant = None;
        if private {
            self.gate.open_private(utc(), None);
        } else {
            self.gate.open(utc());
        }
    }
    fn paired(&mut self, now: i64, matched: bool) -> i64 {
        // Never reuse a generation, even if Windows adjusts the clock.
        self.last_start = utc().max(self.last_start.saturating_add(1));
        self.session = Session::new(self.last_start, now, matched);
        self.last_start
    }
}

struct Live {
    root: PathBuf,
    private: Option<Arc<Profile>>,
    fingerprint: String,
    accept: tokio_rustls::TlsAcceptor,
    state: Mutex<State>,
    history: history::History,
    pairing: Semaphore,
    slots: Arc<Semaphore>,
    clock: Instant,
    stopped: AtomicBool,
    relay: AtomicBool,
    epoch: watch::Sender<u64>,
    network: bool,
    registered: bool,
    screen_only: bool,
    #[cfg(test)]
    simulated_lock: AtomicBool,
    admin: bool,
}

impl Live {
    fn open(
        root: &Path,
        private: Option<Profile>,
        registered: bool,
        network: bool,
    ) -> io::Result<Arc<Self>> {
        let identity = match &private {
            Some(p) => p.identity(),
            None => {
                if registered || root.join("internet.dpapi").try_exists()? {
                    return Err(DENIED.into());
                }
                Controller::ensure_identity(root)?;
                let bytes = rd_controller::read_protected(&root.join("identity.pfx.dpapi"))?;
                Arc::new(Identity::from_pfx(&bytes)?)
            }
        };
        let fingerprint = identity.fingerprint().to_owned();
        let accept = tls::receiver(identity, private.as_ref().map(|p| p.group().to_owned()))?;
        let mut state = State::default();
        state.reset(private.is_some());
        Ok(Arc::new(Self {
            root: root.into(),
            private: private.map(Arc::new),
            fingerprint,
            accept,
            state: Mutex::new(state),
            history: history::History::default(),
            pairing: Semaphore::new(1),
            slots: Arc::new(Semaphore::new(32)),
            clock: Instant::now(),
            stopped: AtomicBool::new(false),
            relay: AtomicBool::new(false),
            epoch: watch::channel(0).0,
            network,
            registered,
            // A process without a verified standard user token can never
            // inherit file, clipboard, diagnostics or update permissions.
            screen_only: crate::user_context::standard_sid().is_none(),
            #[cfg(test)]
            simulated_lock: AtomicBool::new(false),
            admin: rd_controller::is_admin(root),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn now(&self) -> i64 {
        (self.clock.elapsed().as_nanos() / 100) as i64
    }
    fn running(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }
    fn permitted(&self) -> bool {
        self.running()
            && rd_desktop::receiver_enabled(&self.root, self.admin)
            && match &self.private {
                Some(profile) => profile.current(),
                None => self
                    .root
                    .join("internet.dpapi")
                    .try_exists()
                    .is_ok_and(|exists| !exists),
            }
    }
    fn stop(&self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            let mut state = self.state();
            state.grant = None;
            state.gate.close();
            state.session = Session::default();
            self.epoch
                .send_modify(|value| *value = value.wrapping_add(1));
        }
    }
    fn end(&self, started: i64) -> io::Result<()> {
        let mut state = self.state();
        if started <= 0 || state.grant.is_none() || state.session.started != started {
            return Err(DENIED.into());
        }
        state.reset(self.private.is_some());
        self.epoch
            .send_modify(|value| *value = value.wrapping_add(1));
        Ok(())
    }
    fn status(&self) -> Value {
        let running = self.running();
        let mut state = self.state();
        let phase = state.session.phase(self.now());
        let paired = running && matches!(phase, Phase::Connected | Phase::Reconnecting);
        let connected = paired && phase == Phase::Connected;
        let ready = running && state.session.interrupted.is_none();
        let started_ticks = state.session.started;
        let session = if paired {
            state.snapshot().unwrap_or_default()
        } else {
            Value::Null
        };
        let code = if ready && !paired {
            state.gate.current(utc()).0
        } else {
            None
        };
        json!({"agentRunning":running,"supportEnabled":running,"current":running,
            "ready":ready,"relay":self.relay.load(Ordering::Acquire),"paired":paired,
            "busy":self.pairing.available_permits()==0,"receiving":paired,"connected":connected,
            "mobileController":session["mobileController"],
            "startedUtc":session["startedUtc"],"disconnectDeadlineUtc":session["disconnectDeadlineUtc"],
            "pairingCode":code,"started":started_ticks,"updating":false})
    }

    // A check applies to exactly the grant for which it was started. A
    // delayed reply cannot renew a replacement session or extend a deadline.
    async fn recheck(&self, p: &Profile) {
        let (started, controller, mobile) = {
            let mut state = self.state();
            let started = state.session.started;
            let Some(grant) = state.grant.as_mut() else {
                return;
            };
            let Some(controller) = grant.controller.clone() else {
                return;
            };
            if !grant.lease.due(self.now() / 10000) {
                return;
            }
            (started, controller, grant.peer.mobile().map(str::to_owned))
        };
        let status = limited(
            timeout(
                Duration::from_secs(8),
                p.check(&controller, mobile.as_deref()),
            )
            .await,
        )
        .unwrap_or(0);
        let revoke = {
            let mut state = self.state();
            if state.session.started != started || state.grant.is_none() {
                return;
            }
            let grant = state.grant.as_mut().unwrap();
            let now = self.now() / 10000;
            !grant.lease.renew(now, status)
        };
        if revoke {
            let _ = self.end(started);
        }
    }

    fn interrupt(&self) {
        let mut state = self.state();
        if state.session.interrupt(self.now()) {
            if let Some(grant) = &mut state.grant {
                grant.running.cancel_all();
                grant.clipboard.pause();
                grant.synchronized = false;
            }
            self.epoch
                .send_modify(|value| *value = value.wrapping_add(1));
        }
    }

    async fn watch(self: Arc<Self>) {
        let mut last = Instant::now();
        while self.running() {
            sleep(Duration::from_millis(500)).await;
            let access = desktop_access();
            if !self.permitted() || self.registered && access == DesktopAccess::Unavailable {
                self.stop();
                break;
            }
            if access == DesktopAccess::Interrupted {
                self.interrupt();
            }
            if last.elapsed() >= Duration::from_secs(3) {
                last = Instant::now();
                if self.admin != rd_controller::is_admin(&self.root) {
                    self.stop();
                    break;
                }
            }
            let expired = {
                let mut state = self.state();
                if state.grant.is_none() {
                    continue;
                }
                let phase = state.session.phase(self.now());
                let grant = state.grant.as_ref().unwrap();
                if phase == Phase::Reconnecting {
                    grant.clipboard.pause();
                }
                if access == DesktopAccess::Unavailable
                    || !grant.peer.allows("session.heartbeat")
                    || phase == Phase::Expired
                    || self.private.is_some() && !grant.lease.valid(self.now() / 10000)
                {
                    Some(state.session.started)
                } else {
                    None
                }
            };
            if let Some(started) = expired {
                let _ = self.end(started);
            }
        }
    }

    // HTTPS renewal must never hold up desktop changes or session expiry.
    async fn renew(self: Arc<Self>, profile: Arc<Profile>) {
        while self.running() {
            sleep(Duration::from_millis(500)).await;
            if self.permitted() {
                self.recheck(&profile).await
            }
        }
    }

    fn serve<S>(self: &Arc<Self>, socket: S)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        if !self.running() {
            return;
        }
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            return;
        };
        let live = self.clone();
        let mut epoch = self.epoch.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _=epoch.changed()=>{},
                _=live.connection(socket)=>{}
            }
            drop(slot);
        });
    }

    async fn connection<S: AsyncRead + AsyncWrite + Unpin + Send>(
        self: &Arc<Self>,
        socket: S,
    ) -> io::Result<()> {
        let mut stream =
            limited(timeout(Duration::from_secs(10), self.accept.accept(socket)).await)?;
        let certificate = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or(DENIED)?;
        let peer = tls::Controller::from_leaf(
            certificate.as_ref(),
            self.private.as_ref().map(|p| p.group()),
        )
        .ok_or(DENIED)?;
        self.requests(&mut stream, peer).await
    }

    async fn listen(self: Arc<Self>, listener: TcpListener) {
        while self.running() {
            let Ok((socket, _)) = listener.accept().await else {
                self.stop();
                break;
            };
            let _ = socket.set_nodelay(true);
            self.serve(socket);
        }
    }

    async fn relay(self: Arc<Self>, profile: Arc<Profile>) {
        use rd_receiver::Event;
        let (tx, rx) = std::sync::mpsc::sync_channel(32);
        let registration = profile.listen(tx, self.network);
        tokio::pin!(registration);
        while self.running() {
            tokio::select! {
                _=&mut registration=>break,
                _=sleep(Duration::from_millis(50))=>{}
            }
            while let Ok(event) = rx.try_recv() {
                match event {
                    Event::RelayConnected { connected, .. } => {
                        self.relay.store(connected, Ordering::Release)
                    }
                    Event::Open { channel, .. } => {
                        let live = self.clone();
                        let profile = profile.clone();
                        tokio::spawn(async move {
                            if let Ok(Ok(stream)) =
                                timeout(Duration::from_secs(10), profile.channel(&channel)).await
                            {
                                live.serve(rd_controller::relay_stream(stream));
                            }
                        });
                    }
                    Event::ProfileChanged | Event::Stopped | Event::Removed => {
                        self.stop();
                        return;
                    }
                    Event::Incoming(_) | Event::Ready => {}
                }
            }
        }
        self.relay.store(false, Ordering::Release);
    }
}

pub(crate) struct Agent {
    live: Arc<Live>,
    pool: Option<Runtime>,
}

impl Agent {
    fn new(live: Arc<Live>) -> io::Result<Self> {
        let pool = runtime()?;
        pool.spawn(live.clone().watch());
        if let Some(profile) = &live.private {
            pool.spawn(live.clone().renew(profile.clone()));
        }
        Ok(Self {
            live,
            pool: Some(pool),
        })
    }
    pub(crate) fn start(root: &Path, local: bool, resume: bool) -> io::Result<Self> {
        let profile = if local {
            Profile::load(root)?
        } else {
            Profile::start(root, resume)?
        };
        // Never invite a Windows Firewall grant from an unelevated app.
        let network = !local
            && crate::cli_platform::status(&|| false).is_ok_and(|s| {
                s["identityVerified"] == true
                    && s["available"] == true
                    && s["firewallReady"] == true
            });
        let live = Live::open(root, profile, false, network)?;
        if !live.permitted() {
            return Err(DENIED.into());
        }
        let ip = if network {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        let agent = Self::new(live.clone())?;
        let pool = agent.pool.as_ref().unwrap();
        let listener = pool.block_on(TcpListener::bind((ip, PORT)))?;
        pool.spawn(live.clone().listen(listener));
        if let Some(profile) = live.private.clone() {
            if !local {
                pool.spawn(live.relay(profile));
            }
        } else if local || network {
            let name = rd_local_api::machine_name()?;
            pool.spawn(async move {
                if let Ok(udp) = tokio::net::UdpSocket::bind((ip, PORT + 1)).await {
                    let _ = rd_receiver::discover_local(udp, &name, &live.fingerprint, || {
                        live.permitted()
                    })
                    .await;
                }
            });
        }
        Ok(agent)
    }
    pub(crate) fn status(&self) -> Value {
        self.live.status()
    }
    pub(crate) fn end_if(&self, started: i64) -> io::Result<()> {
        self.live.end(started)
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.live.stop();
        if let Some(runtime) = self.pool.take() {
            runtime.shutdown_timeout(Duration::from_secs(2))
        }
    }
}
