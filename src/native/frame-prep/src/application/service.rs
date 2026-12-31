//! Signed Windows support host. The service crate owns SCM, local pipes,
//! cancellation and caller verification. All installation paths come from
//! Windows known folders and the single live registration.
mod profile;
mod worker;

use super::PUBLISHER;
use crate::{deployment, firewall, service_control};
use profile::{Binding, Profile};
use rd_support_service::{self as broker, Caller, Event, Fact, Host, Job};
use rd_update_job::{
    Product, digest, durable, pin_file,
    security::{self, Registration},
    service,
    storage::Paths,
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;
const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;

#[derive(Default)]
struct State {
    profile: Option<Binding>,
    standby: broker::Standby,
    network: Option<worker::Network>,
    desktop: Option<worker::Desktop>,
    workspace: Option<Caller>,
    direct: Option<Caller>,
    session: Option<u32>,
    generation: u64,
    launched: bool,
    relay: bool,
    parking: bool,
    stopping: bool,
    shutdown: bool,
}

impl State {
    fn enabled(&self) -> bool {
        !self.stopping && !self.shutdown && self.profile.as_ref().is_some_and(Binding::enabled)
    }

    fn park(&mut self) -> bool {
        if self.workspace.as_ref().is_some_and(worker::alive) || self.desktop.is_some() {
            return false;
        }
        let enabled = self.enabled();
        self.parking = self.standby.try_park(enabled);
        self.parking
    }
}

struct Platform {
    paths: Paths,
    root: PathBuf,
    user: Registration,
    state: Mutex<State>,
    changed: Condvar,
}

impl Platform {
    fn lock(&self) -> io::Result<MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| io::ErrorKind::Other.into())
    }

    fn pending(&self) -> io::Result<bool> {
        crate::cli_platform::update_pending(&self.paths)
    }

    fn installed_images(&self) -> io::Result<[File; 2]> {
        let app = self.paths.app();
        let service = self.paths.broker();
        durable::safe(app)?;
        durable::safe(service)?;
        let files = [pin_file(app)?, pin_file(service)?];
        Product::inspect(app, PUBLISHER)?;
        Product::inspect(service, PUBLISHER)?;
        if digest(&files[0])? != digest(&files[1])? {
            return Err(DENIED.into());
        }
        Ok(files)
    }

    fn receiver(&self) -> io::Result<PathBuf> {
        Ok(if service::standby(&self.paths)? {
            service::trial::receiver_path(&self.paths)
        } else {
            self.paths.app().to_owned()
        })
    }

    fn desktop_root(&self) -> io::Result<PathBuf> {
        Ok(service::registered_profile(&self.user)?.join(r"AppData\Local\RemoteDebugger"))
    }

    fn read_profile(&self, commit: bool) -> io::Result<Option<Binding>> {
        Profile::load(
            &self.root,
            &self.user.sid,
            &self.desktop_root()?,
            commit && !self.pending()?,
        )
    }

    fn configure(&self, caller: &Caller, args: &Value) -> io::Result<Value> {
        if caller.sid != self.user.sid || caller.session == 0 {
            return Err(DENIED.into());
        }
        let profile = Profile::parse(&self.root, &self.user.sid, &self.desktop_root()?, args)?;
        let enabled = profile.binding.is_some();
        let mut state = self.lock()?;
        state.observe(&self.user.sid);
        if enabled && (self.pending()? || state.session != Some(caller.session))
            || state.stopping
            || state.parking
            || !broker::request_active()
        {
            return Err(DENIED.into());
        }
        if enabled && !profile.binding.as_ref().is_some_and(Binding::enabled) {
            return Err(DENIED.into());
        }
        if state.profile != profile.binding || !enabled {
            state.retire();
            state.profile = None;
            state.profile = profile.store(&self.root)?;
            state.direct = enabled.then(|| caller.clone());
            self.changed.notify_all();
        }
        Ok(json!({"enabled":enabled}))
    }

    fn watch(&self) {
        let mut reload = Instant::now();
        let mut retry = Instant::now();
        loop {
            let Ok(mut state) = self.lock() else {
                break;
            };
            if state.stopping || state.shutdown || state.parking {
                break;
            }
            if !self.pending().unwrap_or(true) {
                if Instant::now() >= reload {
                    let profile = self.read_profile(false).ok().flatten();
                    if state.profile != profile {
                        state.retire();
                        state.profile = profile;
                    }
                    reload = Instant::now() + Duration::from_secs(30);
                }
                state.observe(&self.user.sid);
                if !state.enabled() {
                    if state.network.is_some() {
                        state.retire();
                    }
                } else if state.direct.is_none()
                    && Instant::now() >= retry
                    && self.ensure_network(&mut state).is_err()
                {
                    retry = Instant::now() + Duration::from_secs(5);
                }
            }
            if self
                .changed
                .wait_timeout(state, Duration::from_secs(1))
                .is_err()
            {
                break;
            }
        }
    }

    fn maintain(&self, job: Job, caller: &Caller, args: &Value) -> io::Result<Value> {
        let allowed = || {
            caller.sid == self.user.sid
                && broker::active_admin(caller)
                && !self.pending().unwrap_or(true)
                && broker::request_active()
        };
        if !allowed() || !args.as_object().is_some_and(|o| o.is_empty()) {
            return Err(DENIED.into());
        }
        let _lock = durable::update_lock(&self.paths.product)?;
        let _images = self.installed_images()?;
        if !allowed() {
            return Err(DENIED.into());
        }
        let repair = job == Job::MaintenanceRepairRD;
        if repair {
            service::ensure_query_access()?;
            if !allowed() {
                return Err(DENIED.into());
            }
            self.launch_access()?;
            if !allowed() {
                return Err(DENIED.into());
            }
        }
        Ok(json!({"verified":true,"launchAccessChecked":repair}))
    }

    fn launch_access(&self) -> io::Result<()> {
        security::permit_interactive(&self.paths.product, true)?;
        security::permit_interactive(self.paths.app(), true)
    }

    fn refresh(&self, caller: &Caller, args: &Value) -> io::Result<Value> {
        let arguments: Vec<String> = serde_json::from_value(args["arguments"].clone())?;
        if !matches!(arguments.as_slice(), [flag,_] if flag == "--support-refresh-launch")
            || caller.sid != self.user.sid
            || self.pending()?
            || !broker::active_admin(caller)
        {
            return Err(DENIED.into());
        }
        let _images = self.installed_images()?;
        if !broker::request_active() {
            return Err(DENIED.into());
        }
        let code = deployment::refresh_worker(&self.paths, &arguments)?;
        Ok(json!({"exitCode":code}))
    }
}

struct Service {
    platform: Arc<Platform>,
    watcher: Mutex<Option<JoinHandle<()>>>,
}

impl Host for Service {
    fn event(&self, event: Event) -> io::Result<()> {
        let platform = &self.platform;
        match event {
            Event::Start => {
                security::secure_directory(&platform.root, None)?;
                let mut state = platform.lock()?;
                state.standby.start();
                state.generation = broker::generation();
                state.profile = platform.read_profile(false).ok().flatten();
            }
            Event::ClearWan => firewall::clear_lease()?,
            Event::Supervise => {
                let mut watcher = self.watcher.lock().map_err(|_| io::ErrorKind::Other)?;
                if watcher.is_some() {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                let shared = platform.clone();
                *watcher = Some(
                    thread::Builder::new()
                        .name("rd-owner".into())
                        .spawn(move || shared.watch())?,
                );
            }
            Event::Session { .. } => {
                let mut state = platform.lock()?;
                state.disconnect();
                state.session = None;
                state.launched = false;
                platform.changed.notify_all();
            }
            Event::KeepActive => platform.lock()?.standby.keep_active(),
            Event::NotifyShutdown => {
                platform.lock()?.shutdown = true;
                platform.changed.notify_all();
            }
            Event::Cancel => {
                platform.lock()?.stopping = true;
                platform.changed.notify_all();
            }
            Event::StopWorkers | Event::Release => {
                platform.lock()?.stopping = true;
                platform.changed.notify_all();
                if let Some(thread) = self
                    .watcher
                    .lock()
                    .map_err(|_| io::ErrorKind::Other)?
                    .take()
                {
                    thread.join().map_err(|_| io::ErrorKind::Other)?;
                }
                platform.lock()?.retire();
            }
            Event::Workspace(caller) => {
                let mut state = platform.lock()?;
                if state.parking || state.stopping {
                    return Err(DENIED.into());
                }
                state.workspace = Some(caller);
            }
            Event::QueryAccess => service::ensure_query_access()?,
            Event::ApplicationAccess => {
                let _images = platform.installed_images()?;
                platform.launch_access()?;
            }
            Event::AfterCommit => {
                let mut state = platform.lock()?;
                if let Ok(profile) = platform.read_profile(true) {
                    state.profile = profile;
                }
            }
            Event::Enroll => {
                // A private build cannot create or change an enrollment.
                if !self.probe(Fact::Ready)?
                    || !platform.paths.install.join("enrolled.txt").is_file()
                {
                    return Err(DENIED.into());
                }
            }
        }
        Ok(())
    }

    fn owns_worker(&self, caller: &Caller) -> bool {
        self.platform
            .lock()
            .is_ok_and(|mut state| state.owns_worker(caller))
    }

    fn probe(&self, fact: Fact) -> io::Result<bool> {
        let platform = &self.platform;
        match fact {
            Fact::Update => platform.pending(),
            Fact::Ready => Ok(platform.paths.install.join("ready.json").try_exists()?
                && service::trial::registered_updater(&platform.paths)?),
            Fact::Enabled => Ok(platform.lock()?.enabled()),
            Fact::FirewallReady => firewall::ready(&platform.receiver()?),
            Fact::Park => Ok(platform.lock()?.park()),
        }
    }

    fn standby_target(&self, pid: u32) -> io::Result<u32> {
        service_control::inspect(true, pid)?;
        Ok(self.platform.lock()?.target())
    }

    fn standby_delivery(&self, worker: u32, body: &[u8]) -> io::Result<bool> {
        let mut state = self.platform.lock()?;
        if worker == 0
            || state.target() != worker
            || !state.profile.as_ref().is_some_and(|p| p.accepts(body))
        {
            return Err(DENIED.into());
        }
        let request = broker::push_delivery(worker, body)?;
        state.standby.delivered();
        if request {
            state.standby.keep_active();
            self.platform.changed.notify_all();
        }
        Ok(true)
    }

    fn request(&self, job: Job, caller: &Caller, args: &Value) -> io::Result<Value> {
        let platform = &self.platform;
        if !broker::request_active() {
            return Err(DENIED.into());
        }
        match job {
            Job::UnattendedConfigure => platform.configure(caller, args),
            Job::UnattendedAttach => platform.attach(caller, args),
            Job::UnattendedClaim | Job::UnattendedDesktopStatus | Job::UnattendedReleaseDesktop => {
                if caller.sid != platform.user.sid || caller.session == 0 {
                    return Err(DENIED.into());
                }
                let mut state = platform.lock()?;
                state.observe(&platform.user.sid);
                match job {
                    Job::UnattendedClaim => platform.claim(&mut state, caller),
                    Job::UnattendedDesktopStatus => Ok(state.status(caller, args)),
                    Job::UnattendedReleaseDesktop => state.release(caller, args["end"] == true),
                    _ => Err(io::ErrorKind::Unsupported.into()),
                }
            }
            Job::MaintenanceRefresh => platform.refresh(caller, args),
            Job::MaintenanceVerifyRD | Job::MaintenanceRepairRD => {
                platform.maintain(job, caller, args)
            }
            Job::FirewallEnsure => {
                let receiver = platform.receiver()?;
                firewall::ensure(&receiver)?;
                Ok(json!({"ready":firewall::ready(&receiver)?}))
            }
            Job::UpdateStatus => {
                let active = platform.pending()?;
                Ok(json!({"state":if active {"Replacing"} else {"Idle"}, "active":active}))
            }
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

pub(super) fn run() -> io::Result<i32> {
    security::require_system()?;
    if !rd_local_api::machine_name()?.eq_ignore_ascii_case("PC-PATRICE") {
        return Err(DENIED.into());
    }
    let paths = Paths::system()?;
    let user = Registration::at(&paths, PUBLISHER, paths.config())?;
    if user.sid == "S-1-5-18" {
        return Err(DENIED.into());
    }
    let platform = Arc::new(Platform {
        root: paths.state.join("Unattended"),
        user,
        paths,
        state: Mutex::new(State::default()),
        changed: Condvar::new(),
    });
    broker::run(Arc::new(Service {
        platform,
        watcher: Mutex::new(None),
    }))
}
