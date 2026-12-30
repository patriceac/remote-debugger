//! Windows resident support service. Only a real request wakes the session broker.
#![windows_subsystem = "windows"]
mod broker;
mod mailbox;
mod standby;

use std::{env, ffi::OsString, fs, io, path::PathBuf, sync::mpsc, time::Duration};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

const NAME: &str = "RemoteDebuggerStandby";
define_windows_service!(start, service_main);

fn main() -> windows_service::Result<()> {
    service_dispatcher::start(NAME, start)
}

#[derive(Clone, Copy)]
enum Change {
    Stop,
    Session,
}

struct Install {
    product: PathBuf,
    state: PathBuf,
    sid: String,
}

fn installed() -> io::Result<Install> {
    let path = |var| {
        env::var_os(var)
            .map(PathBuf::from)
            .ok_or(io::ErrorKind::NotFound)
    };
    let product = path("ProgramFiles")?.join("RemoteDebugger");
    let state = path("ProgramData")?.join(r"RemoteDebugger\Support");
    let exe = product.join(r"Support\RemoteDebugger.Standby.exe");
    if !exe
        .as_os_str()
        .eq_ignore_ascii_case(env::current_exe()?.as_os_str())
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    for dir in [
        &product,
        &product.join("Support"),
        &state,
        &state.join("Unattended"),
    ] {
        if dir.exists() {
            ensure_local(dir)?;
        }
    }
    let file = state.join("platform.json");
    ensure_local(&file)?;
    let config: serde_json::Value = serde_json::from_slice(&fs::read(file)?)?;
    let sid = config["registeredUserSid"].as_str().unwrap_or_default();
    if config["protocolVersion"] != 1
        || !sid.starts_with("S-1-")
        || !config["registeredApplicationPath"]
            .as_str()
            .is_some_and(|p| {
                product
                    .join("RemoteDebugger.exe")
                    .as_os_str()
                    .eq_ignore_ascii_case(std::ffi::OsStr::new(p))
            })
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Install {
        product,
        state,
        sid: sid.to_owned(),
    })
}

fn ensure_local(path: &std::path::Path) -> io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    if fs::symlink_metadata(path)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn service_main(_: Vec<OsString>) {
    let (wake, changes) = mpsc::channel();
    let Ok(handle) = service_control_handler::register(NAME, move |event| {
        let signal = match event {
            ServiceControl::Stop | ServiceControl::Shutdown => Change::Stop,
            ServiceControl::SessionChange(_) => Change::Session,
            ServiceControl::Interrogate => return ServiceControlHandlerResult::NoError,
            _ => return ServiceControlHandlerResult::NotImplemented,
        };
        let _ = wake.send(signal);
        ServiceControlHandlerResult::NoError
    }) else {
        return;
    };
    let report = |state, code| {
        handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP
                    | ServiceControlAccept::SHUTDOWN
                    | ServiceControlAccept::SESSION_CHANGE
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: Duration::ZERO,
            process_id: None,
        })
    };
    let Ok(paths) = installed() else {
        let _ = report(ServiceState::Stopped, 13);
        return;
    };
    if report(ServiceState::Running, 0).is_err() {
        return;
    }
    let result = standby::serve(&paths, changes);
    let _ = report(ServiceState::Stopped, if result.is_ok() { 0 } else { 1064 });
}
