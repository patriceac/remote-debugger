//! Only the provisioned support broker is controllable. Standby is read-only.
use crate::user_context::folder;
use rd_update_job::service::{BROKER, STANDBY};
use std::{io, path::PathBuf, ptr::null, slice};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_NOT_ACTIVE, LocalFree,
    },
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    System::Services::*,
    UI::Shell::{CommandLineToArgvW, FOLDERID_ProgramFiles},
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn support() -> io::Result<PathBuf> {
    Ok(folder(&FOLDERID_ProgramFiles)?.join(r"RemoteDebugger\Support"))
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

pub(super) fn inspect(standby: bool, pid: u32) -> io::Result<()> {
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

pub(super) fn ensure_running(wait: impl Fn(u32) -> io::Result<()>) -> io::Result<()> {
    let service = Service::open(BROKER, SERVICE_QUERY_STATUS)?;
    let mut requested = false;
    let mut delay = 0;
    loop {
        wait(delay)?;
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

#[cfg(test)]
mod tests {
    use super::*;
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
