//! Windows service lifetime for the installed, signed support host.
//! No network endpoints, credentials or per-user tokens cross this boundary.
#[path = "../../update-job/src/acl.rs"]
mod acl;
mod broker;
mod cache;
mod cim;
mod console;
mod delivery;
mod dispatch;
mod peer;
mod pipe_io;
mod power_execution;
mod power_journal;
mod attention;
mod service_launch;
mod share;
mod standby;
mod startup;
mod supervisor;
mod update_check;
#[cfg(test)]
#[path = "../../frame-prep/src/update_client.rs"]
mod update_client;
mod updater;
#[path = "../../desktop-cli/src/account.rs"]
mod user_context;
mod wire;
mod wts;
use std::{
    ffi::OsString,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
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

const NAME: &str = "RemoteDebuggerSupport";
const FAILED: u32 = 1064;
const INTERVAL: Duration = Duration::from_secs(2);
type Host = extern "system" fn(u32, u32, i32) -> i32;
static HOST: Mutex<Option<Host>> = Mutex::new(None);
static SESSION: AtomicU64 = AtomicU64::new(1);
define_windows_service!(start, service_main);

#[unsafe(no_mangle)]
pub extern "system" fn rd_session_generation() -> u64 {
    SESSION.load(Ordering::Acquire)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
enum Action {
    Start = 1,
    ClearWan,
    RecoverPower,
    Listen,
    Supervise,
    Standby,
    Background,
    ResetShares,
    Session,
    PowerSession,
    Probe,
    KeepActive,
    Park,
    NotifyShutdown,
    Cancel,
    Drain,
    StopPower,
    StopWorkers,
    StopUpdates,
    Release,
}

const STARTUP: [Action; 6] = [
    Action::ClearWan,
    Action::RecoverPower,
    Action::Listen,
    Action::Supervise,
    Action::Standby,
    Action::Background,
];
const CHANGE: [Action; 3] = [Action::ResetShares, Action::Session, Action::PowerSession];
const CLEANUP: [Action; 5] = [
    Action::Drain,
    Action::ClearWan,
    Action::StopPower,
    Action::StopWorkers,
    Action::StopUpdates,
];

fn status(state: ServiceState, code: u32) -> ServiceStatus {
    use ServiceState::*;
    let pending = matches!(state, StartPending | StopPending);
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: if state == Running {
            ServiceControlAccept::STOP
                | ServiceControlAccept::SHUTDOWN
                | ServiceControlAccept::SESSION_CHANGE
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: ServiceExitCode::Win32(code),
        checkpoint: u32::from(pending),
        wait_hint: if pending {
            Duration::from_secs(30)
        } else {
            Duration::ZERO
        },
        process_id: None,
    }
}

// One consumer serializes session changes, parking and shutdown. The Windows
// handler never waits for a pipe or calls into the broker on an SCM thread.
fn serve(
    mut report: impl FnMut(ServiceState, u32) -> bool,
    mut host: impl FnMut(Action, u32, i32) -> i32,
    mut next: impl FnMut() -> Result<ServiceControl, mpsc::RecvTimeoutError>,
) {
    use ServiceState::*;
    use mpsc::RecvTimeoutError::*;
    if !report(StartPending, 0) {
        return;
    }
    let mut shutdown = false;
    let mut code = FAILED;
    let created = host(Action::Start, 0, 0) == 0;
    if created && STARTUP.into_iter().all(|step| host(step, 0, 0) == 0) && report(Running, 0) {
        loop {
            match next() {
                Ok(ServiceControl::Shutdown) => {
                    shutdown = true;
                    code = 0;
                    break;
                }
                Ok(ServiceControl::Stop) => {
                    code = 0;
                    break;
                }
                Ok(ServiceControl::SessionChange(c)) => {
                    if !CHANGE.into_iter().all(|step| {
                        host(step, c.reason.to_raw(), c.notification.session_id as i32) == 0
                    }) {
                        break;
                    }
                }
                Ok(_) => {}
                Err(Timeout) => {
                    let step = if startup::busy(|fact| host(Action::Probe, 0, fact)) {
                        Action::KeepActive
                    } else {
                        Action::Park
                    };
                    match host(step, 0, 0) {
                        0 => continue,
                        1 if step == Action::Park => {
                            code = 0;
                            break;
                        }
                        _ => break,
                    }
                }
                Err(Disconnected) => break,
            }
        }
    }
    report(StopPending, 0);
    // Only Windows shutdown preserves a pending restart. Cancellation also
    // releases the token source allocated before a failed host constructor.
    // Never let one failed watcher skip the remaining cleanup callbacks.
    let mut finish = |step, id| {
        if host(step, 0, id) != 0 {
            code = FAILED;
        }
    };
    if shutdown {
        finish(Action::NotifyShutdown, 0);
    }
    finish(Action::Cancel, 0);
    if created {
        for step in CLEANUP {
            finish(step, i32::from(shutdown && step == Action::StopPower));
        }
    }
    finish(Action::Release, 0);
    report(Stopped, code);
}

fn service_main(_: Vec<OsString>) {
    let Some(host) = HOST.lock().ok().and_then(|slot| *slot) else {
        return;
    };
    let (send, events) = mpsc::channel();
    let Ok(handle) = service_control_handler::register(NAME, move |event| {
        match event {
            ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::SessionChange(_) => {
                // Invalidate in-flight work immediately, even when the main
                // service loop is still draining the preceding WTS event.
                SESSION.fetch_add(1, Ordering::AcqRel);
                let _ = send.send(event);
            }
            ServiceControl::Interrogate => {}
            _ => return ServiceControlHandlerResult::NotImplemented,
        }
        ServiceControlHandlerResult::NoError
    }) else {
        return;
    };
    serve(
        |state, code| handle.set_service_status(status(state, code)).is_ok(),
        |action, reason, id| {
            if action == Action::Probe && id == startup::POWER_JOURNAL {
                return i32::from(power_journal::pending());
            }
            host(action as u32, reason, id)
        },
        || events.recv_timeout(INTERVAL),
    );
}

// The signed host keeps this delegate alive until the dispatcher returns.
#[unsafe(no_mangle)]
pub extern "system" fn rd_support_run(handler: Option<Host>) -> u32 {
    let Some(handler) = handler else { return 87 };
    {
        let Ok(mut slot) = HOST.lock() else {
            return FAILED;
        };
        if slot.is_some() {
            return FAILED;
        }
        *slot = Some(handler);
    }
    let result = service_dispatcher::start(NAME, start);
    if let Ok(mut slot) = HOST.lock() {
        *slot = None;
    }
    if result.is_ok() { 0 } else { FAILED }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_service::service::{SessionChangeParam, SessionChangeReason, SessionNotification};

    #[test]
    fn forwards_session_changes_and_only_announces_real_shutdown() {
        let mut events = [
            Ok(ServiceControl::SessionChange(SessionChangeParam {
                reason: SessionChangeReason::SessionLock,
                notification: SessionNotification {
                    size: 8,
                    session_id: 7,
                },
            })),
            Err(mpsc::RecvTimeoutError::Timeout),
            Ok(ServiceControl::Shutdown),
        ]
        .into_iter();
        let mut calls = Vec::new();
        let mut states = Vec::new();
        serve(
            |state, code| {
                states.push((state, code));
                true
            },
            |a, r, id| {
                if a != Action::Probe {
                    calls.push((a, r, id));
                }
                0
            },
            || events.next().unwrap(),
        );
        assert_eq!(
            calls,
            [
                (Action::Start, 0, 0),
                (Action::ClearWan, 0, 0),
                (Action::RecoverPower, 0, 0),
                (Action::Listen, 0, 0),
                (Action::Supervise, 0, 0),
                (Action::Standby, 0, 0),
                (Action::Background, 0, 0),
                (Action::ResetShares, 7, 7),
                (Action::Session, 7, 7),
                (Action::PowerSession, 7, 7),
                (Action::Park, 0, 0),
                (Action::NotifyShutdown, 0, 0),
                (Action::Cancel, 0, 0),
                (Action::Drain, 0, 0),
                (Action::ClearWan, 0, 0),
                (Action::StopPower, 0, 1),
                (Action::StopWorkers, 0, 0),
                (Action::StopUpdates, 0, 0),
                (Action::Release, 0, 0),
            ]
        );
        use ServiceState::*;
        assert_eq!(
            states,
            [
                (StartPending, 0),
                (Running, 0),
                (StopPending, 0),
                (Stopped, 0)
            ]
        );
    }

    #[test]
    fn idle_or_failed_start_stops_once_without_shutdown_notice() {
        for failed in [false, true] {
            let mut last = None;
            let mut calls = Vec::new();
            serve(
                |state, code| {
                    last = Some((state, code));
                    true
                },
                |action, _, id| {
                    if action == Action::StopPower {
                        assert_eq!(id, 0);
                    }
                    calls.push(action);
                    match action {
                        Action::Listen if failed => -1,
                        Action::Park => 1,
                        _ => 0,
                    }
                },
                || Err(mpsc::RecvTimeoutError::Timeout),
            );
            assert!(!calls.contains(&Action::NotifyShutdown));
            assert_eq!(calls.contains(&Action::Park), !failed);
            assert_eq!(calls.iter().filter(|&&a| a == Action::Cancel).count(), 1);
            assert!(calls.ends_with(&[
                Action::Cancel,
                Action::Drain,
                Action::ClearWan,
                Action::StopPower,
                Action::StopWorkers,
                Action::StopUpdates,
                Action::Release,
            ]));
            assert_eq!(
                last,
                Some((ServiceState::Stopped, if failed { FAILED } else { 0 }))
            );
        }
    }

    #[test]
    fn busy_probe_failure_prevents_parking_and_cleanup_survives_a_failed_step() {
        let mut events = [
            Err(mpsc::RecvTimeoutError::Timeout),
            Ok(ServiceControl::Stop),
        ]
        .into_iter();
        let mut calls = Vec::new();
        let mut last = None;
        serve(
            |state, code| {
                last = Some((state, code));
                true
            },
            |action, _, _| {
                calls.push(action);
                if matches!(action, Action::Probe | Action::Drain) {
                    -1
                } else {
                    0
                }
            },
            || events.next().unwrap(),
        );
        assert!(calls.contains(&Action::KeepActive));
        assert!(!calls.contains(&Action::Park));
        assert!(calls.ends_with(&[Action::StopWorkers, Action::StopUpdates, Action::Release]));
        assert_eq!(last, Some((ServiceState::Stopped, FAILED)));
    }
}
