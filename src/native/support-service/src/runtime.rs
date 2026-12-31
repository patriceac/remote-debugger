//! Statically linked service host. Only the SCM dispatcher owns this lifetime.
//! Pipe descriptors and caller facts never come from the request body.
mod connection;
use crate::{Action, Job, acl, broker, pipe_io, power_journal, standby, startup};
use base64::{Engine, engine::general_purpose::STANDARD};
pub use connection::request_active;
use rd_update_job::{
    Product, durable, legacy,
    security::{self, Registration},
    storage::Paths,
};
use serde_json::Value;
use std::{
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject},
    },
    core::w,
};

use rd_update_job::{AUTHORITY, DEBUGGER_PUBLISHER as PUBLISHER};
const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Caller {
    pub pid: u32,
    pub ticks: i64,
    pub session: u32,
    pub sid: String,
    pub image: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fact {
    Update,
    Ready,
    Enabled,
    FirewallReady,
    Park,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Start,
    ClearWan,
    Supervise,
    Session { reason: u32, id: i32 },
    KeepActive,
    NotifyShutdown,
    Cancel,
    StopWorkers,
    Release,
    QueryAccess,
    ApplicationAccess,
    AfterCommit,
    Enroll,
    Workspace(Caller),
}

/// Effects owned by the installed application. The service verifies the peer and
/// selects a typed operation before passing any application arguments to it.
pub trait Host: Send + Sync {
    fn event(&self, event: Event) -> io::Result<()>;
    fn owns_worker(&self, caller: &Caller) -> bool;
    fn request(&self, job: Job, caller: &Caller, args: &Value) -> io::Result<Value>;
    fn probe(&self, fact: Fact) -> io::Result<bool>;
    fn standby_target(&self, _pid: u32) -> io::Result<u32> {
        Err(DENIED.into())
    }
    fn standby_delivery(&self, _worker: u32, _body: &[u8]) -> io::Result<bool> {
        Err(DENIED.into())
    }
}

pub(super) fn require_installed() -> io::Result<()> {
    security::require_system()?;
    let paths = Paths::system()?;
    if !std::env::current_exe()?
        .as_os_str()
        .eq_ignore_ascii_case(paths.broker().as_os_str())
    {
        return Err(DENIED.into());
    }
    Ok(())
}

/// Return an existing, unlocked console login only. A partial WTS reply is
/// never treated as evidence of an available desktop.
pub fn registered_console(sid: &str) -> Option<u32> {
    let session = crate::wts::rd_console_active();
    crate::wts::unlocked(session as i32, sid).then_some(session)
}

pub fn active_admin(caller: &Caller) -> bool {
    registered_console(&caller.sid) == Some(caller.session)
        && crate::dispatch::console_admin(caller)
        && legacy::process_start(caller.pid).is_ok_and(|at| at == Some(caller.ticks))
}

/// Existing one-use dispatcher for the installed user's interactive receiver.
/// The service cannot select an account, executable, data path or arbitrary flags.
pub fn start_registered_receiver(session: u32, expected_generation: u64) -> io::Result<u32> {
    use crate::{user_context::standard_token_sid, wts};
    use rd_update_job::{pin_file, service::registered_profile};
    require_installed()?;
    let paths = Paths::system()?;
    let user = Registration::at(&paths, PUBLISHER, paths.config())?;
    let profile = registered_profile(&user)?.join(r"AppData\Local\RemoteDebugger");
    let _image = pin_file(paths.app())?;
    let info = Product::inspect(paths.app(), PUBLISHER)?;
    if registered_console(&user.sid) != Some(session)
        || rd_update_job::version(&info.version)? != rd_update_job::file_version(paths.broker())?
    {
        return Err(DENIED.into());
    }
    let token = wts::user_token(session as i32, &user.sid)?;
    let root = profile.to_str().ok_or(DENIED)?;
    if standard_token_sid(&token).as_ref() != Some(&user.sid)
        || registered_console(&user.sid) != Some(session)
        || crate::generation() != expected_generation
    {
        return Err(DENIED.into());
    }
    let (pid, _) = wts::launch::start(
        &wts::launch::duplicate(&token)?,
        &["--startup", "--data-root", root, "--local-request"],
        &paths.product,
    )?;
    u32::try_from(pid).map_err(|_| DENIED.into())
}

fn event() -> io::Result<OwnedHandle> {
    let raw = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn pipe_security(sid: &str) -> io::Result<acl::Local> {
    acl::valid_sid(sid)?;
    // Deny Network before all grants. No client receives CREATE_PIPE_INSTANCE.
    acl::descriptor(&format!("D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;0x12019B;;;{sid})"))
}

struct Service {
    host: Arc<dyn Host>,
    paths: Paths,
    registration: Registration,
    application: Vec<u16>,
    stop: OwnedHandle,
}

impl Service {
    fn open(host: Arc<dyn Host>) -> io::Result<Self> {
        let paths = Paths::system()?;
        for path in [paths.broker(), paths.app(), paths.config()] {
            durable::safe(path)?;
        }
        let registration = Registration::at(&paths, PUBLISHER, paths.config())?;
        let installed = Product::inspect(paths.broker(), PUBLISHER)?;
        let version = registration.config["serviceVersion"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidData)?;
        if rd_update_job::version(version)? != rd_update_job::version(&installed.version)? {
            return Err(DENIED.into());
        }
        let application = paths.app().as_os_str().encode_wide().collect();
        let stop = event()?;
        Ok(Self {
            host,
            paths,
            registration,
            application,
            stop,
        })
    }

    fn fact(&self, id: i32) -> io::Result<bool> {
        match id {
            startup::UPDATE => self.host.probe(Fact::Update),
            startup::POWER_JOURNAL => Ok(power_journal::pending(&self.paths)),
            startup::TRIAL => self.paths.support.join("pending-update.json").try_exists(),
            startup::FEED => self.paths.install.join("applying.json").try_exists(),
            startup::STANDBY => legacy::active(&self.paths),
            startup::READY => self.host.probe(Fact::Ready),
            startup::ENROLLED => self.paths.install.join("enrolled.txt").try_exists(),
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    fn read(&self, id: i32) -> i32 {
        self.fact(id).map(i32::from).unwrap_or(-1)
    }

    fn effect(&self, id: i32) -> i32 {
        if pipe_io::stopped(self.stop.as_raw_handle()) {
            return -1;
        }
        let event = match id {
            startup::QUERY_ACCESS => Event::QueryAccess,
            startup::APPLICATION_ACCESS => Event::ApplicationAccess,
            startup::AFTER_COMMIT => Event::AfterCommit,
            startup::ENROLL => Event::Enroll,
            _ => return -1,
        };
        if self.host.event(event).is_ok() {
            0
        } else {
            -1
        }
    }

    fn listen(&self, ready: Arc<OwnedHandle>) -> io::Result<()> {
        let security = pipe_security(&self.registration.sid)?;
        broker::listen(
            w!(r"\\.\pipe\RemoteDebugger.Support.v1"),
            security.0,
            self.stop.as_raw_handle(),
            ready.as_raw_handle(),
            |pipe, peer| {
                let _ = self.serve(pipe, peer);
            },
        )
    }

    fn background(&self) -> io::Result<()> {
        let security = pipe_security("S-1-5-4")?;
        let authority = STANDARD
            .decode(AUTHORITY)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        check(startup::background(
            self.stop.as_raw_handle(),
            security.0,
            &authority,
            PUBLISHER,
            &|id| self.read(id),
            &|id| self.effect(id),
        ))
    }

    fn standby(&self) -> io::Result<()> {
        let security = pipe_security("S-1-5-18")?;
        check(standby::listen(
            security.0,
            self.stop.as_raw_handle(),
            self.host.as_ref(),
        ))
    }
}

fn check(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}

pub(super) struct Lifetime {
    host: Arc<dyn Host>,
    service: Option<Arc<Service>>,
    workers: Vec<JoinHandle<io::Result<()>>>,
}

impl Lifetime {
    pub(super) fn new(host: Arc<dyn Host>) -> Self {
        Self {
            host,
            service: None,
            workers: Vec::new(),
        }
    }

    fn service(&self) -> io::Result<&Arc<Service>> {
        self.service
            .as_ref()
            .ok_or(io::ErrorKind::NotConnected.into())
    }

    fn start(
        &mut self,
        name: &str,
        task: impl FnOnce(&Service) -> io::Result<()> + Send + 'static,
    ) -> io::Result<()> {
        let service = self.service()?.clone();
        self.workers.push(
            thread::Builder::new()
                .name(name.into())
                .spawn(move || task(&service))?,
        );
        Ok(())
    }

    fn listen(&mut self) -> io::Result<()> {
        let ready = Arc::new(event()?);
        let gate = ready.clone();
        self.start("rd-broker", move |service| service.listen(gate))?;
        let handles = [ready.as_raw_handle(), self.workers[0].as_raw_handle()];
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 10000) } {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => Err(io::ErrorKind::TimedOut.into()),
            _ => Err(io::Error::other(
                "The local support listener failed to start.",
            )),
        }
    }

    fn drain(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut result = Ok(());
        for worker in self.workers.drain(..) {
            let left = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            if unsafe { WaitForSingleObject(worker.as_raw_handle(), left) } != WAIT_OBJECT_0 {
                result = Err(io::ErrorKind::TimedOut.into());
            } else if let Err(e) = worker
                .join()
                .unwrap_or_else(|_| Err(io::ErrorKind::Other.into()))
            {
                result = Err(e);
            }
        }
        result
    }

    pub(super) fn apply(&mut self, action: Action, reason: u32, id: i32) -> io::Result<i32> {
        let event = match action {
            Action::Start => {
                self.service = Some(Arc::new(Service::open(self.host.clone())?));
                Event::Start
            }
            Action::ClearWan => Event::ClearWan,
            Action::Listen => return self.listen().map(|()| 0),
            Action::Supervise => Event::Supervise,
            Action::Standby => return self.start("rd-standby", Service::standby).map(|()| 0),
            Action::Background => {
                return self.start("rd-background", Service::background).map(|()| 0);
            }
            Action::Session => Event::Session { reason, id },
            Action::Probe => return self.service()?.fact(id).map(i32::from),
            Action::KeepActive | Action::Park
                if self.workers.iter().any(JoinHandle::is_finished) =>
            {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            Action::KeepActive => Event::KeepActive,
            Action::Park => return self.host.probe(Fact::Park).map(i32::from),
            Action::NotifyShutdown => Event::NotifyShutdown,
            Action::Cancel => {
                if let Some(service) = &self.service
                    && unsafe { SetEvent(service.stop.as_raw_handle()) } == 0
                {
                    let _ = self.host.event(Event::Cancel);
                    return Err(io::Error::last_os_error());
                }
                Event::Cancel
            }
            Action::Drain => return self.drain().map(|()| 0),
            Action::StopWorkers => Event::StopWorkers,
            Action::Release => {
                self.service = None;
                Event::Release
            }
        };
        self.host.event(event).map(|()| 0)
    }
}
