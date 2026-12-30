//! Both update-check routes send the same fixed user control to the installed updater.
use crate::{
    startup::{ENROLLED, FEED, Probe, READY, TRIAL},
    version_info::{VersionInfo, version, wide},
};
use std::{
    ffi::{CStr, OsStr, OsString, c_char},
    path::Path,
    ptr,
};
use windows_service::{
    service::{ServiceAccess, ServiceState, UserEventCode},
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

type Check = Result<(), &'static CStr>;
const NOT_READY: &CStr = c"The Windows updater is not ready for immediate checks.";
const BAD_VERSION: &CStr =
    c"The software version could not be verified. Install a numbered release before updating.";

fn registered(command: &OsStr, exe: &Path) -> bool {
    let mut expected = OsString::from("\"");
    expected.push(exe);
    expected.push("\"");
    let (a, b) = (wide(command), wide(expected));
    // Compare the entire quoted command line, including any extra arguments.
    a.len() == b.len()
        && unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
                == CSTR_EQUAL
        }
}

fn ready(read: Probe) -> Check {
    if read(READY) != 1 || read(ENROLLED) != 1 {
        return Err(c"The Windows updater is not enrolled.");
    }
    if read(TRIAL) != 0 || read(FEED) != 0 {
        return Err(c"Finish the current update first.");
    }
    Ok(())
}

pub(super) fn check_now(read: Probe) -> Check {
    ready(read)?;
    // The host's Ready probe checks its provisioned path. Derive the sibling
    // updater path locally so no request can supply a command or service name.
    let host = std::env::current_exe().map_err(|_| NOT_READY)?;
    let root = host.parent().and_then(Path::parent).ok_or(NOT_READY)?;
    let exe = root.join(r"Updater\RemoteDebugger.Updater.exe");
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|_| NOT_READY)?;
    let service = manager
        .open_service(
            "RemoteDebuggerUpdater",
            ServiceAccess::QUERY_CONFIG
                | ServiceAccess::QUERY_STATUS
                | ServiceAccess::USER_DEFINED_CONTROL,
        )
        .map_err(|_| NOT_READY)?;
    let config = service.query_config().map_err(|_| NOT_READY)?;
    if !registered(config.executable_path.as_os_str(), &exe)
        || service.query_status().map_err(|_| NOT_READY)?.current_state != ServiceState::Running
    {
        return Err(NOT_READY);
    }
    let release = VersionInfo::read(&exe)
        .and_then(|v| v.string("FileVersion"))
        .and_then(|s| version(&s))
        .map_err(|_| BAD_VERSION)?;
    if release < [1, 0, 6, 0] {
        return Err(NOT_READY);
    }
    ready(read)?;
    service
        .notify(UserEventCode::from_raw(128).map_err(|_| NOT_READY)?)
        .map_err(|_| NOT_READY)?;
    Ok(())
}

// The host copies this static error text. Null means the SCM accepted the request.
#[unsafe(no_mangle)]
pub extern "system" fn rd_update_check_now(read: Probe) -> *const c_char {
    check_now(read).err().map_or(ptr::null(), CStr::as_ptr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_committed_enrolled_host_and_exact_registration_are_eligible() {
        extern "system" fn committed(fact: i32) -> i32 {
            i32::from(matches!(fact, READY | ENROLLED))
        }
        extern "system" fn pending(fact: i32) -> i32 {
            i32::from(fact == FEED || committed(fact) == 1)
        }
        extern "system" fn missing(_: i32) -> i32 {
            -1
        }
        assert!(ready(committed).is_ok());
        assert!(ready(pending).is_err());
        assert!(ready(missing).is_err());
        let exe = Path::new(r"C:\Program Files\RemoteDebugger\Updater\RemoteDebugger.Updater.exe");
        let command = format!("\"{}\"", exe.display());
        assert!(registered(OsStr::new(&command.to_lowercase()), exe));
        assert!(!registered(OsStr::new(&format!("{command} /other")), exe));
        assert!(!registered(exe.as_os_str(), exe));
    }
}
