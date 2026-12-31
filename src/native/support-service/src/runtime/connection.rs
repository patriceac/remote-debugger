//! The process handle, identity and pipe stay bound for the whole connection.
//! Refresh leases are local to this stream. No request chooses a job id.
use super::{Caller, DENIED, Event, Fact, Job, PUBLISHER, Service};
use crate::{broker, dispatch, generation, peer::Peer, pipe_io, updater, wire};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io,
    os::windows::io::{AsRawHandle, OwnedHandle},
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::WAIT_TIMEOUT,
    System::{Pipes::PeekNamedPipe, Threading::WaitForSingleObject},
};

struct Watch {
    pipe: OwnedHandle,
    stop: OwnedHandle,
    process: OwnedHandle,
    generation: u64,
    deadline: Instant,
    admin: Option<Caller>,
}

impl Watch {
    fn active(&self) -> bool {
        let mut pending = 0;
        Instant::now() < self.deadline
            && generation() == self.generation
            && !pipe_io::stopped(self.stop.as_raw_handle())
            && unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT }
            && unsafe {
                PeekNamedPipe(
                    self.pipe.as_raw_handle(),
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &mut pending,
                    ptr::null_mut(),
                ) != 0
            }
            && self
                .admin
                .as_ref()
                .is_none_or(|caller| pending == 0 && dispatch::console_admin(caller))
    }

    fn run(self, action: impl FnOnce() -> io::Result<Value>) -> io::Result<Value> {
        if !self.active() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                REQUEST.take();
            }
        }
        if REQUEST.with_borrow(Option::is_some) {
            return Err(DENIED.into());
        }
        REQUEST.set(Some(self));
        let _reset = Reset;
        let data = action()?;
        if !request_active() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(data)
    }
}

thread_local! { static REQUEST: RefCell<Option<Watch>> = const { RefCell::new(None) }; }

/// Check the current synchronous broker request before a side effect and during
/// a bounded wait. Returns false outside the verified callback, including on
/// other threads, after disconnect or on a Windows session change.
pub fn request_active() -> bool {
    REQUEST.with_borrow(|watch| watch.as_ref().is_some_and(Watch::active))
}

impl Service {
    fn status(&self, caller: &Caller) -> io::Result<Value> {
        Ok(json!({
            "protocolVersion": 1,
            "registeredApplicationPath": self.paths.app(),
            "publisherThumbprint": PUBLISHER,
            "serviceVersion": self.registration.config["serviceVersion"],
            "unattendedSupport": self.host.probe(Fact::Enabled)?,
            "interactiveInput": false,
            "identityVerified": true,
            "processId": caller.pid,
            "sessionId": caller.session,
            "firewallReady": self.host.probe(Fact::FirewallReady)?,
            "message": "Privileged local support is available for this registered interactive application."
        }))
    }

    fn dispatch(&self, job: Job, caller: &Caller, args: &Value) -> io::Result<Value> {
        match job {
            Job::PlatformStatus => self.status(caller),
            Job::MaintenanceOpen => {
                let id = wire::uuid().ok_or(io::ErrorKind::Other)?.replace('-', "");
                Ok(json!({"active":true,"leaseId":id,"processId":caller.pid,
                    "sessionId":caller.session,"protocolVersion":1,"interactiveInput":false}))
            }
            Job::MaintenanceRefresh if args["file"].as_str() != self.paths.app().to_str() => {
                Err(io::ErrorKind::InvalidInput.into())
            }
            Job::UpdaterCheckNow => {
                updater::check_now(&|id| self.read(id))
                    .map_err(|e| io::Error::other(e.to_string_lossy().into_owned()))?;
                Ok(json!({"requested":true}))
            }
            _ => self.host.request(job, caller, args),
        }
    }

    pub(super) fn serve(&self, pipe: &OwnedHandle, peer: &Peer) -> io::Result<()> {
        let caller = peer.caller().ok_or(DENIED)?;
        let system = caller.sid == "S-1-5-18";
        if system {
            if !caller
                .image
                .as_os_str()
                .eq_ignore_ascii_case(self.paths.app().as_os_str())
                || !self.host.owns_worker(&caller)
            {
                return Err(DENIED.into());
            }
        } else {
            if !peer.registered(&self.registration.sid, &self.application) {
                return Err(DENIED.into());
            }
            self.host.event(Event::Workspace(caller.clone()))?;
        }
        broker::pump(
            pipe.as_raw_handle(),
            self.stop.as_raw_handle(),
            |bytes, lease| {
                if !peer.alive() {
                    return None;
                }
                let owned = system && self.host.owns_worker(&caller);
                wire::respond(
                    bytes,
                    lease,
                    dispatch::access(&caller, owned),
                    |job, args, seconds| {
                        let current = generation();
                        if matches!(job, Job::MaintenanceOpen | Job::MaintenanceRefresh)
                            && (system || caller.session == 0 || caller.ticks <= 0)
                        {
                            return Err(DENIED.into());
                        }
                        if job == Job::MaintenanceRefresh
                            && (!peer.at_console(&self.application)
                                || !dispatch::console_admin(&caller))
                        {
                            return Err(DENIED.into());
                        }
                        Watch {
                            pipe: pipe.try_clone()?,
                            stop: self.stop.try_clone()?,
                            process: peer.process_handle()?,
                            generation: current,
                            deadline: Instant::now() + Duration::from_secs(seconds.into()),
                            admin: (job == Job::MaintenanceRefresh).then(|| caller.clone()),
                        }
                        .run(|| self.dispatch(job, &caller, args))
                    },
                )
            },
        );
        Ok(())
    }
}
