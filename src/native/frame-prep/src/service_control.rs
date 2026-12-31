//! Only the provisioned support broker is controllable. Standby is read-only.
#[path = "../../update-job/src/registration.rs"]
mod registration;

use crate::user_context::folder;
use registration::{BROKER, STANDBY, wide};
use std::{
    io,
    path::PathBuf,
    ptr::{null, null_mut},
    slice, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_INVALID_DATA, ERROR_SERVICE_ALREADY_RUNNING,
        ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE, ERROR_TIMEOUT, HANDLE, LocalFree,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Security::{Authorization::*, *},
    Storage::FileSystem::DELETE,
    System::{Services::*, Threading::WaitForSingleObject},
    UI::Shell::{CommandLineToArgvW, FOLDERID_ProgramFiles},
};

fn support() -> io::Result<PathBuf> {
    Ok(folder(&FOLDERID_ProgramFiles)?.join(r"RemoteDebugger\Support"))
}

fn error(e: io::Error) -> i32 {
    e.raw_os_error().unwrap_or(ERROR_INVALID_DATA as i32)
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct Local(*mut std::ffi::c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

fn with_query_access(sddl: &str) -> io::Result<Option<String>> {
    let mut descriptor = null_mut();
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl).as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    })?;
    let descriptor = Local(descriptor);
    let (mut acl, mut present) = (null_mut(), 0);
    check(unsafe { GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut 0) })?;
    if present == 0 || acl.is_null() {
        return Ok(None);
    }
    let query = SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS;
    // The Windows parser owns and validates the ACE data until descriptor drops.
    for index in 0..unsafe { (*acl).AceCount } {
        let mut ptr = null_mut();
        check(unsafe { GetAce(acl, index.into(), &mut ptr) })?;
        let header = unsafe { &*ptr.cast::<ACE_HEADER>() };
        const ACCESS_ALLOWED: u8 = 0;
        if header.AceType != ACCESS_ALLOWED || u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
            continue;
        }
        let ace = ptr.cast::<ACCESS_ALLOWED_ACE>();
        if unsafe {
            (*ace).Mask & query == query
                && IsWellKnownSid((&raw mut (*ace).SidStart).cast(), WinInteractiveSid) != 0
        } {
            return Ok(None);
        }
    }
    // Extract just the DACL, preserving custom rules and their original order.
    let (mut text, mut len) = (null_mut(), 0);
    check(unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor.0,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            &mut len,
        )
    })?;
    let _owned = Local(text.cast());
    let dacl = String::from_utf16(unsafe { slice::from_raw_parts(text, len as usize) })
        .map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(Some(format!(
        "{}(A;;CCLC;;;IU)",
        dacl.trim_end_matches('\0')
    )))
}

fn ensure_query_access() -> io::Result<()> {
    let result = registration::sc("sdshow")?.output()?;
    if !result.status.success() {
        return Err(io::Error::from_raw_os_error(
            result.status.code().unwrap_or(1),
        ));
    }
    let current = std::str::from_utf8(&result.stdout).map_err(|_| io::ErrorKind::InvalidData)?;
    if let Some(updated) = with_query_access(current.trim())? {
        let status = registration::sc("sdset")?.arg(updated).output()?.status;
        if !status.success() {
            return Err(io::Error::from_raw_os_error(status.code().unwrap_or(1)));
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
extern "system" fn rd_service_query_access() -> i32 {
    ensure_query_access().map_or_else(error, |_| 0)
}

#[unsafe(no_mangle)]
extern "system" fn rd_service_standby() -> i32 {
    match support().and_then(|path| registration::standby(&path)) {
        Ok(value) => i32::from(value),
        Err(e) => -error(e),
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn rd_service_configure(sid: *const u16, len: i32) -> i32 {
    if sid.is_null() || !(1..=184).contains(&len) {
        return ERROR_INVALID_DATA as i32;
    }
    // The host supplies the canonical, length-delimited SecurityIdentifier.
    let Ok(sid) = String::from_utf16(unsafe { slice::from_raw_parts(sid, len as usize) }) else {
        return ERROR_INVALID_DATA as i32;
    };
    support()
        .and_then(|path| registration::configure(&path, &sid))
        .map_or_else(error, |_| 0)
}

struct Service(SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}

impl Service {
    fn checked(handle: SC_HANDLE) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }

    fn open(name: &str, access: u32) -> io::Result<Self> {
        let manager = Self::checked(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) })?;
        Self::checked(unsafe { OpenServiceW(manager.0, wide(name).as_ptr(), access) })
    }

    fn status(&self) -> io::Result<SERVICE_STATUS_PROCESS> {
        let mut status = SERVICE_STATUS_PROCESS::default();
        check(unsafe {
            QueryServiceStatusEx(
                self.0,
                SC_STATUS_PROCESS_INFO,
                (&raw mut status).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut 0,
            )
        })?;
        Ok(status)
    }
}

// Compare the values supplied by the SCM while the configuration buffer is
// alive. The broker and standby have separate, fixed command lines.
fn attest(
    status: &SERVICE_STATUS_PROCESS,
    pid: u32,
    account: &[u16],
    command: &[u16],
    expected: &str,
    standby: bool,
) -> bool {
    if pid == 0
        || pid != status.dwProcessId
        || status.dwCurrentState != SERVICE_RUNNING
        || status.dwServiceType & SERVICE_WIN32_OWN_PROCESS == 0
        || command.last() != Some(&0)
        || command.len() < 2
        || account.last() != Some(&0)
    {
        return false;
    }
    let same = |value: *const u16, text: &str| unsafe {
        CompareStringOrdinal(value, -1, wide(text).as_ptr(), -1, 1) == CSTR_EQUAL
    };
    if !same(account.as_ptr(), "LocalSystem") {
        return false;
    }
    if standby {
        return same(command.as_ptr(), &format!("\"{expected}\""));
    }
    let mut count = 0;
    let args = unsafe { CommandLineToArgvW(command.as_ptr(), &mut count) };
    if args.is_null() {
        return false;
    }
    let _owned = Local(args.cast());
    count == 2
        && unsafe {
            same(*args, expected)
                && CompareStringOrdinal(
                    *args.add(1),
                    -1,
                    wide("--platform-service").as_ptr(),
                    -1,
                    0,
                ) == CSTR_EQUAL
        }
}

fn inspect(standby: bool, pid: u32) -> io::Result<()> {
    let (name, image) = if standby {
        (STANDBY, "RemoteDebugger.Standby.exe")
    } else {
        (BROKER, "RemoteDebugger.Support.exe")
    };
    let expected = support()?.join(image);
    let expected = expected.to_str().ok_or(io::ErrorKind::InvalidData)?;
    let service = Service::open(name, SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG)?;
    let status = service.status()?;
    // SCM's maximum configuration size, including both strings. Keep the
    // aligned storage alive through the synchronous report to the host.
    let mut buffer = [0u64; 8192 / 8];
    let config = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    check(unsafe { QueryServiceConfigW(service.0, config, size_of_val(&buffer) as u32, &mut 0) })?;
    let config = unsafe { &*config };
    if config.lpServiceStartName.is_null() || config.lpBinaryPathName.is_null() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let field = |p: *const u16| -> io::Result<&[u16]> {
        // SCM stores both terminated strings in the same 8 KiB buffer.
        let start = (p as usize)
            .checked_sub(buffer.as_ptr() as usize)
            .ok_or(io::ErrorKind::InvalidData)?;
        if start >= size_of_val(&buffer) || start % 2 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let tail = unsafe { slice::from_raw_parts(p, (size_of_val(&buffer) - start) / 2) };
        let end = tail
            .iter()
            .position(|&c| c == 0)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(&tail[..=end])
    };
    if !attest(
        &status,
        pid,
        field(config.lpServiceStartName)?,
        field(config.lpBinaryPathName)?,
        expected,
        standby,
    ) {
        return Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32));
    }
    Ok(())
}

#[unsafe(no_mangle)]
extern "system" fn rd_service_inspect(standby: i32, pid: i32) -> i32 {
    if !matches!(standby, 0 | 1) || pid <= 0 {
        return ERROR_ACCESS_DENIED as i32;
    }
    inspect(standby == 1, pid as u32).map_or_else(error, |_| 0)
}

fn start() -> io::Result<()> {
    let service = Service::open(BROKER, SERVICE_START)?;
    check(unsafe { StartServiceW(service.0, 0, null()) })
}

#[derive(Debug, PartialEq)]
enum Step {
    Ready,
    Start,
    Wait,
    Failed,
}

fn step(state: u32, requested: bool) -> Step {
    match state {
        SERVICE_RUNNING => Step::Ready,
        SERVICE_STOPPED if !requested => Step::Start,
        SERVICE_START_PENDING | SERVICE_STOP_PENDING => Step::Wait,
        _ => Step::Failed,
    }
}

fn ensure_running(cancel: HANDLE) -> io::Result<()> {
    let service = Service::open(BROKER, SERVICE_QUERY_STATUS)?;
    let mut requested = false;
    let mut delay = 0;
    loop {
        match unsafe { WaitForSingleObject(cancel, delay) } {
            WAIT_OBJECT_0 => return Err(io::Error::from_raw_os_error(ERROR_CANCELLED as i32)),
            WAIT_TIMEOUT => (),
            _ => return Err(io::Error::last_os_error()),
        }
        match step(service.status()?.dwCurrentState, requested) {
            Step::Ready => return Ok(()),
            Step::Start => {
                if let Err(e) = start()
                    && e.raw_os_error() != Some(ERROR_SERVICE_ALREADY_RUNNING as i32)
                {
                    return Err(e);
                }
                requested = true;
            }
            Step::Wait => (),
            Step::Failed => {
                return Err(io::Error::from_raw_os_error(
                    ERROR_SERVICE_NOT_ACTIVE as i32,
                ));
            }
        }
        delay = 100;
    }
}

#[unsafe(no_mangle)]
extern "system" fn rd_service_ensure_running(cancel: HANDLE) -> i32 {
    ensure_running(cancel).map_or_else(error, |_| 0)
}

fn wait_for(service: &Service, target: u32, seconds: u64) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        let state = service.status()?.dwCurrentState;
        if state == target {
            return Ok(());
        }
        if target == SERVICE_RUNNING && state != SERVICE_START_PENDING {
            return Err(io::Error::from_raw_os_error(
                ERROR_SERVICE_NOT_ACTIVE as i32,
            ));
        }
        thread::sleep(Duration::from_millis(250));
    }
    Err(io::Error::from_raw_os_error(ERROR_TIMEOUT as i32))
}

fn stop_existing() -> io::Result<()> {
    let service = match Service::open(BROKER, SERVICE_QUERY_STATUS | SERVICE_STOP) {
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => return Ok(()),
        result => result?,
    };
    match service.status()?.dwCurrentState {
        SERVICE_STOPPED => return Ok(()),
        SERVICE_STOP_PENDING => (),
        _ => {
            if let Err(e) = check(unsafe {
                ControlService(
                    service.0,
                    SERVICE_CONTROL_STOP,
                    &mut SERVICE_STATUS::default(),
                )
            }) && e.raw_os_error() != Some(ERROR_SERVICE_NOT_ACTIVE as i32)
            {
                return Err(e);
            }
        }
    }
    wait_for(&service, SERVICE_STOPPED, 30)
}

#[unsafe(no_mangle)]
extern "system" fn rd_service_stop_existing() -> i32 {
    stop_existing().map_or_else(error, |_| 0)
}

#[unsafe(no_mangle)]
extern "system" fn rd_service_remove() -> i32 {
    match Service::open(BROKER, DELETE) {
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => 0,
        Err(e) => error(e),
        Ok(service) => check(unsafe { DeleteService(service.0) }).map_or_else(error, |_| 0),
    }
}

#[unsafe(no_mangle)]
extern "system" fn rd_service_start() -> i32 {
    start().map_or_else(error, |_| 0)
}

#[unsafe(no_mangle)]
extern "system" fn rd_service_wait_ready() -> i32 {
    Service::open(BROKER, SERVICE_QUERY_STATUS)
        .and_then(|service| wait_for(&service, SERVICE_RUNNING, 60))
        .map_or_else(error, |_| 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interactive_access_adds_only_query_rights_once_and_preserves_custom_rules() {
        let original = "D:(D;;WP;;;IU)(A;;RP;;;LS)(A;;CCLCRPRC;;;SY)";
        let updated = with_query_access(original).unwrap().unwrap();
        assert_eq!(updated, format!("{original}(A;;CCLC;;;IU)"));
        assert_eq!(with_query_access(&updated).unwrap(), None);
    }

    #[test]
    fn pipe_must_match_running_system_service_and_exact_command() {
        let status = SERVICE_STATUS_PROCESS {
            dwCurrentState: SERVICE_RUNNING,
            dwProcessId: 731,
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            ..Default::default()
        };
        let path = r"C:\Program Files\RemoteDebugger\Support\RemoteDebugger.Support.exe";
        let cmd = format!("\"{path}\" --platform-service");
        let matches = |pid, account, line: &str, standby| {
            attest(&status, pid, &wide(account), &wide(line), path, standby)
        };
        assert!(matches(731, "LocalSystem", &cmd, false));
        assert!(!matches(730, "LocalSystem", &cmd, false));
        assert!(!matches(731, "LocalService", &cmd, false));
        assert!(!matches(731, "LocalSystem", &format!("{cmd} extra"), false));
        assert!(!matches(731, "LocalSystem", &cmd, true));
        assert!(matches(731, "LocalSystem", &format!("\"{path}\""), true));
    }

    #[test]
    fn demand_start_waits_for_transitions_and_requests_start_only_once() {
        assert_eq!(step(SERVICE_RUNNING, false), Step::Ready);
        assert_eq!(step(SERVICE_STOP_PENDING, false), Step::Wait);
        assert_eq!(step(SERVICE_STOPPED, false), Step::Start);
        assert_eq!(step(SERVICE_START_PENDING, true), Step::Wait);
        assert_eq!(step(SERVICE_STOPPED, true), Step::Failed);
        assert_eq!(step(SERVICE_PAUSED, false), Step::Failed);
    }
}
