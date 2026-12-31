//! The installed standby owns the listening socket. Only the authenticated
//! network worker may hand off an established TLS channel. Requests are
//! interpreted by the user process after a second, independent access check.
use super::*;
use crate::{
    cli_platform::{broker_call, protected_server},
    receiver::host,
    transport::standby_socket,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::elliptic_curve::subtle::ConstantTimeEq;
use rd_controller::wire;
use rd_update_job::{digest_id, legacy::process_start, security::current_user};
use std::os::windows::io::AsRawHandle;
use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer},
    sync::watch,
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
};
use zeroize::Zeroizing;

const PREFIX: &str = "RemoteDebugger.Desktop.";
const READY: Duration = Duration::from_secs(8);
const DEADLINE: Duration = Duration::from_secs(5);

struct Target {
    path: String,
    name: String,
    proof: Zeroizing<String>,
    desktop: u32,
    worker: u32,
    session: u32,
    ticks: i64,
    sid: String,
    registered: bool,
}

fn pid(item: &Value) -> io::Result<u32> {
    item.as_u64()
        .filter(|n| (1..=i32::MAX as u64).contains(n))
        .map(|n| n as u32)
        .ok_or_else(|| INVALID.into())
}

impl Target {
    fn parse(value: &Value) -> io::Result<Self> {
        let name = value["name"]
            .as_str()
            .filter(|n| {
                n.strip_prefix(PREFIX)
                    .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            })
            .ok_or(INVALID)?;
        let proof = value["proof"]
            .as_str()
            .filter(|p| digest_id(p))
            .ok_or(DENIED)?;
        let process = &value["desktopProcess"];
        let desktop = pid(&process["processId"])?;
        let worker = pid(&value["networkProcessId"])?;
        let session = pid(&process["sessionId"])?;
        let sid = process["userSid"]
            .as_str()
            .filter(|s| s.starts_with("S-1-") && *s != "S-1-5-18")
            .ok_or(DENIED)?;
        let ticks = process["startTicks"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or(DENIED)?;
        let registered = value["serviceOwned"] == true;
        if desktop == worker
            || !value["pendingRestartBinding"].is_null()
            || !value["bootId"].is_null()
            || registered && value["userTools"] != false
            || !process["executablePath"].as_str().is_some_and(|s| {
                std::env::current_exe()
                    .is_ok_and(|p| p.as_os_str().eq_ignore_ascii_case(std::ffi::OsStr::new(s)))
            })
        {
            return Err(DENIED.into());
        }
        Ok(Self {
            path: format!(r"\\.\pipe\{name}"),
            name: name.into(),
            proof: Zeroizing::new(proof.to_owned()),
            desktop,
            worker,
            session,
            ticks,
            sid: sid.into(),
            registered,
        })
    }

    fn local(value: &Value) -> io::Result<Self> {
        let target = Self::parse(value)?;
        let process = target.desktop == std::process::id()
            && process_start(target.desktop)? == Some(target.ticks)
            && crate::wts::rd_console_active() == target.session
            && current_user()? == target.sid;
        let facts = u32::from(target.registered) | (u32::from(process) << 1) | 4;
        if !process
            || target.registered
                && host::rd_registered_transport(target.session as i32, target.worker as i32, facts)
                    != 1
        {
            return Err(DENIED.into());
        }
        Ok(target)
    }

    async fn connect(&self) -> io::Result<NamedPipeClient> {
        if self.worker != std::process::id() || !self.registered {
            return Err(DENIED.into());
        }
        loop {
            match ClientOptions::new()
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(&self.path)
            {
                Ok(pipe) => {
                    let mut pid = 0;
                    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0
                        || pid != self.desktop
                        || process_start(pid)? != Some(self.ticks)
                    {
                        return Err(DENIED.into());
                    }
                    return Ok(pipe);
                }
                Err(e)
                    if matches!(
                        e.raw_os_error().map(|n| n as u32),
                        Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
                    ) =>
                {
                    sleep(Duration::from_millis(25)).await
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn monitor(self: Arc<Self>, live: Arc<Live>) {
        while live.running() {
            if self.registered {
                let name = self.name.clone();
                let result = tokio::task::spawn_blocking(move || {
                    broker_call("unattended.desktopStatus", json!({"pipe":name}), 3, &|| {
                        false
                    })
                })
                .await;
                let Ok(Ok(reply)) = result else { break };
                if reply["current"] != true {
                    break;
                }
                live.relay
                    .store(reply["relayConnected"] == true, Ordering::Release);
            }
            sleep(Duration::from_secs(3)).await;
        }
        live.stop()
    }

    async fn accept(
        self: Arc<Self>,
        live: Arc<Live>,
        mut listener: NamedPipeServer,
    ) -> io::Result<()> {
        while live.running() {
            listener.connect().await?;
            let next = protected_server(&self.path, &self.sid, false, false)?;
            let mut pipe = std::mem::replace(&mut listener, next);
            let mut worker = 0;
            if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut worker) } == 0
                || worker != self.worker
            {
                continue;
            }
            let Ok(slot) = live.slots.clone().try_acquire_owned() else {
                continue;
            };
            let live = live.clone();
            let target = self.clone();
            let mut epoch = live.epoch.subscribe();
            tokio::spawn(async move {
                let _slot = slot;
                let connection = async {
                    let header = limited(timeout(DEADLINE, wire::read(&mut pipe)).await)?;
                    let proof = header["proof"].as_str().ok_or(DENIED)?;
                    if !bool::from(target.proof.as_bytes().ct_eq(proof.as_bytes()))
                        || !live.permitted()
                        || !sharing::local()
                    {
                        return Err(io::Error::from(DENIED));
                    }
                    let der = header["client"]
                        .as_str()
                        .filter(|s| s.len() <= 32768)
                        .ok_or(INVALID)?;
                    let der = STANDARD.decode(der).map_err(|_| INVALID)?;
                    let peer =
                        tls::Controller::from_leaf(&der, live.private.as_ref().map(|p| p.group()))
                            .ok_or(DENIED)?;
                    live.requests(&mut pipe, peer).await
                };
                tokio::select! {_=epoch.changed()=>{},_=connection=>{}}
            });
        }
        Ok(())
    }
}

pub(crate) struct Desktop(Agent);

impl Desktop {
    pub(crate) fn bound(transport: &Value) -> bool {
        Target::local(transport).is_ok_and(|t| t.registered)
    }

    pub(crate) fn start(root: &Path, transport: &Value) -> io::Result<Self> {
        let target = Arc::new(Target::local(transport)?);
        if !sharing::local() {
            return Err(DENIED.into());
        }
        let profile = Profile::load(root)?;
        if target.registered && profile.is_none() {
            return Err(DENIED.into());
        }
        let live = Live::open(root, profile, true, !target.registered, target.registered)?;
        if !live.permitted() {
            return Err(DENIED.into());
        }
        let agent = Agent::new(live.clone())?;
        let pool = agent.pool.as_ref().unwrap();
        let listener = {
            let _context = pool.enter();
            protected_server(&target.path, &target.sid, false, true)?
        };
        pool.spawn(target.clone().monitor(live.clone()));
        pool.spawn(async move {
            let _ = target.accept(live.clone(), listener).await;
            live.stop();
        });
        Ok(Self(agent))
    }
    pub(crate) fn current(&self) -> bool {
        self.0.live.running()
    }
    pub(crate) fn status(&self) -> Value {
        self.0.status()
    }
    pub(crate) fn end_if(&self, started: i64) -> io::Result<()> {
        self.0.live.end(started)?;
        self.end();
        Ok(())
    }
    pub(crate) fn end(&self) {
        self.0.live.stop();
        let _ = broker_call("unattended.releaseDesktop", json!({"end":true}), 3, &|| {
            false
        });
    }
}

#[derive(Clone, Default)]
struct Console {
    generation: u64,
    session: u32,
    target: Option<Arc<Target>>,
}

impl Console {
    fn read(value: &Value) -> io::Result<Self> {
        let generation = value["generation"].as_u64().ok_or(INVALID)?;
        if value["mode"] == 0 && value["transport"].is_null() {
            return Ok(Self {
                generation,
                ..Self::default()
            });
        }
        if value["mode"] != 1 {
            return Err(DENIED.into());
        }
        let session = pid(&value["sessionId"])?;
        let target = if value["transport"].is_null() {
            None
        } else {
            let target = Target::parse(&value["transport"])?;
            if !target.registered
                || target.session != session
                || target.worker != std::process::id()
            {
                return Err(DENIED.into());
            }
            Some(Arc::new(target))
        };
        Ok(Self {
            generation,
            session,
            target,
        })
    }
}

struct Network {
    profile: Profile,
    accept: tokio_rustls::TlsAcceptor,
    console: watch::Sender<Console>,
    slots: Arc<Semaphore>,
    preparing: tokio::sync::Mutex<()>,
}

impl Network {
    async fn target(&self, console: &mut watch::Receiver<Console>) -> io::Result<Arc<Target>> {
        let _hold = self.preparing.lock().await;
        let current = console.borrow_and_update().clone();
        if current.session == 0 || !self.profile.current() {
            return Err(DENIED.into());
        }
        if let Some(target) = current.target {
            return Ok(target);
        }
        let generation = current.generation;
        let request = tokio::task::spawn_blocking(move || {
            broker_call(
                "unattended.attach",
                json!({"prepareRegistered":generation}),
                5,
                &|| false,
            )
        })
        .await
        .map_err(io::Error::other)??;
        if request["preparing"] != true {
            return Err(DENIED.into());
        }
        loop {
            console.changed().await.map_err(|_| DENIED)?;
            let next = console.borrow_and_update().clone();
            if next.session != current.session || next.generation != generation {
                return Err(DENIED.into());
            }
            if let Some(target) = next.target {
                return Ok(target);
            }
        }
    }

    async fn forward<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S) -> io::Result<()> {
        let mut tls = limited(timeout(Duration::from_secs(10), self.accept.accept(stream)).await)?;
        let cert = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or(DENIED)?;
        // Verify the live signed client certificate before asking the service
        // to launch any user process. No operation runs in this worker.
        tls::Controller::from_leaf(cert.as_ref(), Some(self.profile.group())).ok_or(DENIED)?;
        let mut console = self.console.subscribe();
        let target = limited(timeout(READY, self.target(&mut console)).await)?;
        let mut pipe = limited(timeout(DEADLINE, target.connect()).await)?;
        limited(
            timeout(
                DEADLINE,
                wire::send(
                    &mut pipe,
                    &json!({
                        "proof":target.proof.as_str(),"client":STANDARD.encode(cert.as_ref())
                    }),
                ),
            )
            .await,
        )?;
        // Closing the lease or switching users drops both directions, even
        // for persistent channels that would otherwise keep reading.
        tokio::select! {
            _=console.changed()=>Err(DENIED.into()),
            result=tokio::io::copy_bidirectional(&mut pipe,&mut tls)=>result.map(drop)
        }
    }
}

pub(crate) struct Forwarder {
    pool: Option<Runtime>,
    network: Arc<Network>,
    stopped: bool,
    relay: bool,
}

impl Forwarder {
    pub(crate) fn start(profile: Profile, initial: Value) -> io::Result<Self> {
        let accept = tls::receiver(profile.identity(), Some(profile.group().to_owned()))?;
        let network = Arc::new(Network {
            profile,
            accept,
            slots: Arc::new(Semaphore::new(32)),
            console: watch::channel(Console::default()).0,
            preparing: tokio::sync::Mutex::new(()),
        });
        let mut host = Self {
            pool: Some(runtime()?),
            network,
            stopped: false,
            relay: false,
        };
        host.apply(initial)?;
        Ok(host)
    }
    pub(crate) fn status(&self) -> Value {
        let live = !self.stopped && self.network.profile.current();
        let busy = self.network.slots.available_permits() != 32;
        json!({"stopped":!live,"listening":live,"paired":busy,"connected":busy,"relay":self.relay})
    }
    pub(crate) fn apply(&mut self, mut state: Value) -> io::Result<()> {
        if state["active"] != true
            || state["shuttingDown"] == true
            || !self.network.profile.current()
        {
            self.stopped = true;
            self.network.console.send_replace(Console::default());
            return Ok(());
        }
        let console = Console::read(&state["serviceConsole"])?;
        self.network.console.send_if_modified(|previous| {
            let same = previous.generation == console.generation
                && previous.session == console.session
                && previous.target.as_ref().map(|t| &t.name)
                    == console.target.as_ref().map(|t| &t.name);
            if !same {
                *previous = console
            }
            !same
        });
        let Some(batch) = state["standby"].as_array_mut() else {
            return Ok(());
        };
        let pool = self.pool.as_ref().ok_or(DENIED)?;
        for entry in batch {
            if entry["worker"] != std::process::id()
                || entry["fingerprint"] != self.network.profile.identity().fingerprint()
                || entry["supportId"] != self.network.profile.support_id()
            {
                return Err(DENIED.into());
            }
            self.relay = entry["connected"].as_bool().ok_or(INVALID)?;
            let network = self.network.clone();
            if let Some(encoded) = entry["socket"].as_str() {
                let info = STANDARD.decode(encoded).map_err(|_| INVALID)?;
                let socket = {
                    let _context = pool.enter();
                    standby_socket(&info)?
                };
                if let Ok(permit) = network.slots.clone().try_acquire_owned() {
                    pool.spawn(async move {
                        let _permit = permit;
                        let _ = network.forward(socket).await;
                    });
                }
            } else if let Value::String(channel) = entry["channel"].take()
                && let Ok(permit) = network.slots.clone().try_acquire_owned()
            {
                pool.spawn(async move {
                    let _permit = permit;
                    if let Ok(Ok(stream)) = timeout(READY, network.profile.channel(&channel)).await
                    {
                        let _ = network.forward(rd_controller::relay_stream(stream)).await;
                    }
                });
            }
        }
        Ok(())
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.network.console.send_replace(Console::default());
        if let Some(pool) = self.pool.take() {
            pool.shutdown_timeout(Duration::from_secs(2))
        }
    }
}

#[test]
fn no_desktop_before_registered_console_approval() {
    assert!(
        Console::read(&json!({"generation":42,"mode":0,"transport":null}))
            .unwrap()
            .target
            .is_none()
    );
    for wrong in [
        json!({"generation":42,"mode":1,"sessionId":0}),
        json!({"generation":42,"mode":3,"sessionId":4}),
        json!({"generation":42,"mode":0,"transport":{}}),
    ] {
        assert!(Console::read(&wrong).is_err());
    }
}
