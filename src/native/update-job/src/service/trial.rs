//! Fixed local registrations for the signed, reversible desktop trial.
//! An existing service must match its configured command and account before
//! being stopped, restarted, removed, or notified.
use super::{
    BROKER, Service, ServiceAccess, ServiceManager, ServiceManagerAccess, ServiceState,
    ServiceType, broker, image, open_process, owned_broker, registered,
    registration::{self, STANDBY},
    status, wait,
};
use crate::{
    require,
    storage::{self, Paths},
};
use std::{
    io,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use windows_service::service::{
    ServiceAction, ServiceActionType, ServiceErrorControl, ServiceFailureActions,
    ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, UserEventCode,
};
use windows_sys::Win32::Foundation::ERROR_SERVICE_DOES_NOT_EXIST;

const UPDATER: &str = "RemoteDebuggerUpdater";

pub fn receiver_path(p: &Paths) -> PathBuf {
    p.support.join("RemoteDebugger.Standby.exe")
}

pub fn updater_path(p: &Paths) -> PathBuf {
    p.install.join("RemoteDebugger.Updater.exe")
}

pub fn registered_updater(p: &Paths) -> io::Result<bool> {
    registered(UPDATER, &format!("\"{}\"", updater_path(p).display()))
}

fn open(name: &str, access: ServiceAccess) -> io::Result<Option<Service>> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(io::Error::other)?;
    match manager.open_service(name, ServiceAccess::QUERY_STATUS | access) {
        Ok(service) => Ok(Some(service)),
        Err(windows_service::Error::Winapi(e))
            if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            Ok(None)
        }
        Err(e) => Err(io::Error::other(e)),
    }
}

fn updater(p: &Paths, access: ServiceAccess) -> io::Result<Service> {
    let s = open(UPDATER, access)?.ok_or(io::ErrorKind::NotFound)?;
    require(registered_updater(p)?)?;
    Ok(s)
}

pub fn receiver_absent() -> io::Result<bool> {
    Ok(open(STANDBY, ServiceAccess::empty())?.is_none())
}

pub fn updater_running(p: &Paths) -> io::Result<bool> {
    let s = updater(p, ServiceAccess::empty())?;
    Ok(status(&s)?.current_state == ServiceState::Running)
}

pub fn refresh_receipt(p: &Paths) -> io::Result<()> {
    require(p.install.join("enrolled.txt").is_file())?;
    let s = updater(p, ServiceAccess::USER_DEFINED_CONTROL)?;
    s.notify(UserEventCode::from_raw(128).map_err(|_| io::ErrorKind::InvalidInput)?)
        .map_err(io::Error::other)?;
    Ok(())
}

pub fn wait_broker(p: &Paths) -> io::Result<()> {
    let s = broker(p, ServiceAccess::QUERY_CONFIG)?.ok_or(io::ErrorKind::NotFound)?;
    let running = wait(&s, ServiceState::Running, 60)?;
    owned_broker(&s, &running, p, false).map(drop)
}

fn stop(s: &Service) -> io::Result<()> {
    match status(s)?.current_state {
        ServiceState::Stopped => return Ok(()),
        ServiceState::StopPending => (),
        _ => {
            s.stop().map_err(io::Error::other)?;
        }
    }
    wait(s, ServiceState::Stopped, 60).map(drop)
}

/// The caller verifies the exact staged updater hash and publisher under the
/// installer lock. Never accept a command or a source path from a journal.
pub fn swap_updater(p: &Paths, hash: &str, pin: &str) -> io::Result<()> {
    let path = updater_path(p);
    let next = storage::suffix(&path, ".new");
    let verify = |file: &std::path::Path| -> io::Result<()> {
        let held = crate::pin_file(file)?;
        require(crate::digest(&held)? == hash)?;
        crate::verify_pinned(file, pin)
    };
    verify(&next)?;
    let s = updater(p, ServiceAccess::STOP | ServiceAccess::START)?;
    stop(&s)?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match storage::replace(&next, &path) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && Instant::now() < until => {
                thread::sleep(Duration::from_millis(100))
            }
            result => break result?,
        }
    }
    verify(&path)?;
    require(registered_updater(p)?)?;
    s.start::<&str>(&[]).map_err(io::Error::other)?;
    wait(&s, ServiceState::Running, 30).map(drop)
}

pub fn install_receiver(p: &Paths, pin: &str, hash: &str) -> io::Result<()> {
    let exe = receiver_path(p);
    storage::safe(&exe)?;
    let held = crate::pin_file(&exe)?;
    require(crate::digest(&held)? == hash)?;
    crate::verify_pinned(&exe, pin)?;
    require(registered(BROKER, &registration::command(&p.support))?)?;
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(io::Error::other)?;
    let info = ServiceInfo {
        name: STANDBY.into(),
        display_name: "Remote Debugger background receiver".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: Vec::new(),
        dependencies: Vec::new(),
        account_name: None,
        account_password: None,
    };
    let s = manager
        .create_service(
            &info,
            ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::CHANGE_CONFIG,
        )
        .map_err(io::Error::other)?;
    require(super::standby(p)?)?;
    s.set_description(
        "Maintains Remote Debugger availability and starts the session broker on demand.",
    )
    .map_err(io::Error::other)?;
    s.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
        reboot_msg: None,
        command: None,
        actions: Some(
            [5, 15, 60]
                .into_iter()
                .map(|delay| ServiceAction {
                    action_type: ServiceActionType::Restart,
                    delay: Duration::from_secs(delay),
                })
                .collect(),
        ),
    })
    .map_err(io::Error::other)?;
    require(
        registration::sc("config")?
            .args(["start=", "demand"])
            .output()?
            .status
            .success(),
    )?;
    storage::remove(&p.state.join("standby.json"))?;
    s.start::<&str>(&[]).map_err(io::Error::other)?;
    wait(&s, ServiceState::Running, 20).map(drop)
}

pub fn remove_receiver(p: &Paths) -> io::Result<()> {
    if let Some(s) = open(STANDBY, ServiceAccess::STOP | ServiceAccess::DELETE)? {
        require(super::standby(p)?)?;
        stop(&s)?;
        s.delete().map_err(io::Error::other)?;
    }
    Ok(())
}

pub fn remove_updater(p: &Paths) -> io::Result<()> {
    if let Some(s) = open(UPDATER, ServiceAccess::STOP | ServiceAccess::DELETE)? {
        require(registered_updater(p)?)?;
        storage::save(&p.install.join("removing"), b"")?;
        stop(&s)?;
        s.delete().map_err(io::Error::other)?;
    }
    Ok(())
}

pub fn remove_broker(p: &Paths) -> io::Result<()> {
    if let Some(s) = broker(p, ServiceAccess::DELETE)? {
        require(status(&s)?.current_state == ServiceState::Stopped)?;
        s.delete().map_err(io::Error::other)?;
    }
    Ok(())
}

pub fn verify_receiver(p: &Paths, pid: u32) -> io::Result<()> {
    let s = open(STANDBY, ServiceAccess::empty())?.ok_or(io::ErrorKind::NotFound)?;
    require(super::standby(p)? && pid != 0)?;
    let running = status(&s)?;
    require(running.current_state == ServiceState::Running && running.process_id == Some(pid))?;
    let process = open_process(pid, false)?;
    require(image(&process, &receiver_path(p))? && status(&s)?.process_id == Some(pid))
}

pub fn verify_registrations(p: &Paths) -> io::Result<()> {
    for (name, command, expected) in [
        (
            BROKER,
            registration::command(&p.support),
            ServiceStartType::OnDemand,
        ),
        (
            STANDBY,
            format!("\"{}\"", receiver_path(p).display()),
            ServiceStartType::AutoStart,
        ),
        (
            UPDATER,
            format!("\"{}\"", updater_path(p).display()),
            ServiceStartType::AutoStart,
        ),
    ] {
        let s = open(name, ServiceAccess::QUERY_CONFIG)?.ok_or(io::ErrorKind::NotFound)?;
        require(registered(name, &command)?)?;
        let config = s.query_config().map_err(io::Error::other)?;
        require(
            config.start_type == expected
                && (expected != ServiceStartType::AutoStart
                    || status(&s)?.current_state == ServiceState::Running),
        )?;
    }
    Ok(())
}
