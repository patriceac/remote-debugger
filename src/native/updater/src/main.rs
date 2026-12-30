#![windows_subsystem = "windows"]

mod feed;
mod files;
mod program_files;
mod schedule;

use files::Install;
use std::{
    ffi::OsString,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::Duration,
};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, SetPriorityClass,
};

const SERVICE: &str = "RemoteDebuggerUpdater";
const CHECK_NOW: u32 = 128;
const MINUTE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct State {
    stopped: bool,
    check: bool,
    recovery_attempted: bool,
}

#[derive(Default)]
struct Control {
    state: Mutex<State>,
    changed: Condvar,
}

impl Control {
    fn set(&self, update: impl FnOnce(&mut State)) {
        update(&mut self.state.lock().unwrap());
        self.changed.notify_all();
    }

    fn stopped(&self) -> bool {
        self.state.lock().unwrap().stopped
    }

    fn wait_for(&self, ready: impl Fn(&State) -> bool) {
        drop(
            self.changed
                .wait_while(self.state.lock().unwrap(), |s| !s.stopped && !ready(s))
                .unwrap(),
        );
    }

    // Like a binary semaphore, coalesce requests during an active check.
    // Other waits observe shutdown without consuming a pending check.
    fn wait(&self, delay: Duration, receive_check: bool) -> bool {
        let (mut state, _) = self
            .changed
            .wait_timeout_while(self.state.lock().unwrap(), delay, |s| {
                !s.stopped && !(receive_check && s.check)
            })
            .unwrap();
        receive_check && std::mem::take(&mut state.check)
    }

    fn handle(&self, control: ServiceControl) -> ServiceControlHandlerResult {
        match control {
            ServiceControl::Stop | ServiceControl::Shutdown => self.set(|s| s.stopped = true),
            ServiceControl::UserEvent(code) if code.to_raw() == CHECK_NOW => {
                self.set(|s| s.check = true)
            }
            ServiceControl::Interrogate => {}
            _ => return ServiceControlHandlerResult::NotImplemented,
        }
        ServiceControlHandlerResult::NoError
    }
}

fn main() -> windows_service::Result<()> {
    service_dispatcher::start(SERVICE, ffi_main)
}

define_windows_service!(ffi_main, service_main);

fn service_main(_: Vec<OsString>) {
    let control = Arc::new(Control::default());
    let events = control.clone();
    let Ok(scm) = service_control_handler::register(SERVICE, move |event| events.handle(event))
    else {
        return;
    };
    let report = |current_state, checkpoint, code| {
        scm.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state,
            controls_accepted: if current_state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(code),
            checkpoint,
            wait_hint: if checkpoint == 0 {
                Duration::ZERO
            } else {
                Duration::from_secs(15)
            },
            process_id: None,
        })
    };
    let _ = report(ServiceState::StartPending, 1, 0);
    let Ok(install) = Install::open() else {
        let _ = report(ServiceState::Stopped, 0, 13);
        return;
    };
    unsafe {
        SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
    }
    if report(ServiceState::Running, 0, 0).is_err() {
        return;
    }
    thread::scope(|scope| {
        let updates = scope.spawn(|| schedule::run(&install, &control));
        let orders = scope.spawn(|| feed::run(&install, &control));
        control.wait_for(|_| false);
        let mut checkpoint = 1;
        // Shutdown closes the worker's cancellation pipe. Do not kill an
        // in-progress file replacement or report stopped before it completes.
        while !updates.is_finished() || !orders.is_finished() {
            let _ = report(ServiceState::StopPending, checkpoint, 0);
            checkpoint += 1;
            for _ in 0..32 {
                if updates.is_finished() && orders.is_finished() {
                    break;
                }
                thread::sleep(Duration::from_millis(250));
            }
        }
    });
    let _ = report(ServiceState::Stopped, 0, 0);
}
