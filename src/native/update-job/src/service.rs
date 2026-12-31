//! Service and application lifecycle for a verified local release transaction.
//! No external command, account, executable path or service name is accepted.
use crate::{checked, legacy, require, security, storage::Paths, wide};
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_service::{
    service::{Service, ServiceAccess, ServiceState, ServiceStatus, ServiceType},
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, ERROR_SERVICE_DOES_NOT_EXIST, HWND, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Security::TOKEN_QUERY,
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        Registry::*,
        RemoteDesktop::*,
        Threading::*,
    },
    UI::{Shell::CSIDL_LOCAL_APPDATA, WindowsAndMessaging::*},
};

mod query_access;
#[path = "registration.rs"]
mod registration;
pub use query_access::ensure_query_access;
pub use registration::{BROKER, STANDBY};
use registration::{read_key, registered};

pub mod trial;

pub fn standby(paths: &Paths) -> io::Result<bool> {
    registration::standby(&paths.support)
}

fn broker(paths: &Paths, access: ServiceAccess) -> io::Result<Option<Service>> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(io::Error::other)?;
    match manager.open_service(BROKER, ServiceAccess::QUERY_STATUS | access) {
        Ok(service) => {
            if !access.is_empty() {
                require(registered(BROKER, &registration::command(&paths.support))?)?;
            }
            Ok(Some(service))
        }
        Err(windows_service::Error::Winapi(e))
            if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            Ok(None)
        }
        Err(e) => Err(io::Error::other(e)),
    }
}

fn status(s: &Service) -> io::Result<ServiceStatus> {
    s.query_status().map_err(io::Error::other)
}

pub fn running(paths: &Paths) -> io::Result<bool> {
    let Some(s) = broker(paths, ServiceAccess::empty())? else {
        return Ok(false);
    };
    Ok(status(&s)?.current_state != ServiceState::Stopped)
}

fn wait(service: &Service, requested: ServiceState, limit: u64) -> io::Result<ServiceStatus> {
    let deadline = Instant::now() + Duration::from_secs(limit);
    loop {
        let current = status(service)?;
        if current.current_state == requested {
            return Ok(current);
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn open_process(id: u32, stop: bool) -> io::Result<OwnedHandle> {
    let mut access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    if stop {
        access |= PROCESS_TERMINATE;
    }
    unsafe {
        let handle = OpenProcess(access, 0, id);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

fn image(handle: &OwnedHandle, expected: &Path) -> io::Result<bool> {
    let mut buffer = vec![0u16; 32768];
    let mut len = buffer.len() as u32;
    unsafe {
        checked(QueryFullProcessImageNameW(
            handle.as_raw_handle(),
            0,
            buffer.as_mut_ptr(),
            &mut len,
        ))?;
    }
    Ok(OsString::from_wide(&buffer[..len as usize]).eq_ignore_ascii_case(expected.as_os_str()))
}

fn owned_broker(
    service: &Service,
    report: &ServiceStatus,
    paths: &Paths,
    stop: bool,
) -> io::Result<OwnedHandle> {
    require(report.service_type == ServiceType::OWN_PROCESS)?;
    let id = report
        .process_id
        .filter(|v| *v != 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    let handle = open_process(id, stop)?;
    let mut session = u32::MAX;
    unsafe {
        checked(ProcessIdToSessionId(id, &mut session))?;
    }
    require(
        session == 0 && image(&handle, paths.broker())? && status(service)?.process_id == Some(id),
    )?;
    Ok(handle)
}

pub fn stop(paths: &Paths) -> io::Result<()> {
    if !running(paths)? {
        return Ok(());
    }
    let Some(s) = broker(paths, ServiceAccess::STOP)? else {
        return Ok(());
    };
    let current = status(&s)?;
    if current.current_state == ServiceState::Stopped {
        return Ok(());
    }
    if (current.current_state == ServiceState::StopPending || s.stop().is_ok())
        && wait(&s, ServiceState::Stopped, 45).is_ok()
    {
        return Ok(());
    }
    // The fallback is restricted to this SCM-owned, exact session-zero image.
    let state = status(&s)?;
    if state.current_state == ServiceState::Stopped {
        return Ok(());
    }
    let process = owned_broker(&s, &state, paths, true)?;
    require(!legacy::busy(paths, false)?)?;
    unsafe {
        checked(TerminateProcess(process.as_raw_handle(), 1))?;
    }
    wait(&s, ServiceState::Stopped, 15).map(drop)
}

pub fn start(paths: &Paths) -> io::Result<()> {
    let s = broker(paths, ServiceAccess::START)?.ok_or(io::ErrorKind::NotFound)?;
    s.start::<&str>(&[]).map_err(io::Error::other)?;
    let running = wait(&s, ServiceState::Running, 60)?;
    owned_broker(&s, &running, paths, false).map(drop)
}

/// Only explicit signed repair restores the existing support registration.
pub fn configure(paths: &Paths, user: &security::Registration) -> io::Result<()> {
    registration::configure(&paths.support, &user.sid)
}

fn close_window(id: u32) -> bool {
    struct Search {
        pid: u32,
        sent: bool,
    }
    unsafe extern "system" fn visit(hwnd: HWND, raw: isize) -> i32 {
        // EnumWindows calls synchronously, so Search is still alive.
        unsafe {
            let item = &mut *(raw as *mut Search);
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == item.pid && IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null()
            {
                item.sent = PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0;
                return 0;
            }
        }
        1
    }
    let mut item = Search {
        pid: id,
        sent: false,
    };
    unsafe {
        EnumWindows(Some(visit), (&raw mut item) as isize);
    }
    item.sent
}

fn exited(process: &OwnedHandle, ms: u32) -> io::Result<bool> {
    match unsafe { WaitForSingleObject(process.as_raw_handle(), ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

fn desktop_process(
    paths: &Paths,
    expected: &Path,
    id: u32,
    stop: bool,
    original: bool,
) -> io::Result<bool> {
    let process = match open_process(id, stop) {
        Ok(p) => p,
        Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => return Ok(false),
        Err(e) if original && e.kind() == io::ErrorKind::PermissionDenied => return Ok(false),
        Err(e) => return Err(e),
    };
    if exited(&process, 0)? || !image(&process, expected)? {
        return Ok(false);
    }
    // Recheck the session while holding the image handle in case the PID was reused.
    let mut other = 0;
    unsafe {
        checked(ProcessIdToSessionId(id, &mut other))?;
    }
    if !interactive_session(other) {
        return Ok(false);
    }
    if stop {
        if original {
            let mut current = 0;
            let mut raw = null_mut();
            unsafe {
                checked(ProcessIdToSessionId(std::process::id(), &mut current))?;
                if current != other {
                    return Ok(false);
                }
                checked(OpenProcessToken(
                    process.as_raw_handle(),
                    TOKEN_QUERY,
                    &mut raw,
                ))?;
                let token = OwnedHandle::from_raw_handle(raw);
                if security::user(token.as_raw_handle())? != security::current_user()? {
                    return Ok(false);
                }
            }
        }
        require(!legacy::active(paths)?)?;
        if (!close_window(id) || !exited(&process, 3000)?) && !exited(&process, 0)? {
            require(!legacy::active(paths)?)?;
            unsafe {
                checked(TerminateProcess(process.as_raw_handle(), 1))?;
            }
        }
        require(exited(&process, 10000)?)?;
    }
    Ok(true)
}

pub fn desktop(paths: &Paths, stop: bool) -> io::Result<bool> {
    product_process(paths, paths.app(), stop, false)
}

pub fn legacy_path() -> io::Result<PathBuf> {
    Ok(crate::storage::folder(CSIDL_LOCAL_APPDATA)?
        .join(r"Programs\Remote Debugger\RemoteDebugger.exe"))
}

pub fn close_original(paths: &Paths) -> io::Result<()> {
    product_process(paths, paths.app(), true, true)?;
    product_process(paths, &legacy_path()?, true, true).map(drop)
}

/// Never forcibly close an active desktop in order to replace a trial.
pub fn workspace_running(paths: &Paths) -> io::Result<bool> {
    product_process(
        paths,
        &paths.product.join("RemoteDebugger.Desktop.exe"),
        false,
        false,
    )
}

pub fn close_tray(paths: &Paths) -> io::Result<()> {
    product_process(
        paths,
        &paths.product.join("RemoteDebugger.Tray.exe"),
        true,
        false,
    )
    .map(drop)
}

fn interactive_session(session: u32) -> bool {
    !matches!(session, 0 | WTS_CURRENT_SESSION)
}

fn product_process(paths: &Paths, expected: &Path, stop: bool, original: bool) -> io::Result<bool> {
    let name = wide(expected.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    // The legacy service has a session-zero worker named RemoteDebugger.exe.
    // Only the service manager should stop it. Get session IDs before opening
    // process handles, since even querying that worker can return access denied.
    let mut entries = null_mut();
    let mut count = 0;
    let ids: Vec<_> = unsafe {
        checked(WTSEnumerateProcessesW(
            WTS_CURRENT_SERVER_HANDLE,
            0,
            1,
            &mut entries,
            &mut count,
        ))?;
        require(!entries.is_null())?;
        let ids = std::slice::from_raw_parts(entries, count as usize)
            .iter()
            .filter(|entry| {
                interactive_session(entry.SessionId)
                    && entry.ProcessId != std::process::id()
                    && !entry.pProcessName.is_null()
                    && CompareStringOrdinal(entry.pProcessName, -1, name.as_ptr(), -1, 1)
                        == CSTR_EQUAL
            })
            .map(|entry| entry.ProcessId)
            .collect();
        WTSFreeMemory(entries.cast());
        ids
    };
    let mut running = false;
    for id in ids {
        running |= desktop_process(paths, expected, id, stop, original)?;
    }
    Ok(running)
}

#[test]
fn desktop_scan_excludes_service_and_unspecified_sessions() {
    assert!(!interactive_session(0));
    assert!(!interactive_session(WTS_CURRENT_SESSION));
    assert!(interactive_session(1));
    assert!(interactive_session(12));
}

pub fn starts_at_sign_in(user: &security::Registration) -> bool {
    registered_profile(user).is_ok_and(|profile|{
        profile.join(r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\Remote Debugger.lnk").is_file()
    })
}

/// Use only the registered account's local profile, never a path submitted
/// in a worker command or claimed in user-writable configuration.
pub fn registered_profile(user: &security::Registration) -> io::Result<std::path::PathBuf> {
    require(user.sid.strip_prefix("S-1-").is_some_and(|s| {
        s.split('-')
            .all(|field| !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit()))
    }))?;
    let key = format!(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{}",
        user.sid
    );
    let profile = std::path::PathBuf::from(read_key(
        &key,
        "ProfileImagePath",
        RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
    )?);
    require(
        matches!(profile.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_))),
    )?;
    crate::durable::safe(&profile)?;
    Ok(profile)
}

/// Return the verified desktop to its original console user without elevation.
pub fn relaunch(paths: &Paths, user: &security::Registration) -> io::Result<()> {
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if matches!(session, 0 | u32::MAX) {
            return Ok(());
        }
        let mut token = null_mut();
        if WTSQueryUserToken(session, &mut token) == 0 {
            return Ok(());
        }
        let token = OwnedHandle::from_raw_handle(token);
        if security::user(token.as_raw_handle())? != user.sid
            || WTSGetActiveConsoleSessionId() != session
        {
            return Ok(());
        }
        let mut desktop = wide(r"winsta0\default");
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop.as_mut_ptr(),
            ..Default::default()
        };
        let mut env = null_mut();
        checked(CreateEnvironmentBlock(&mut env, token.as_raw_handle(), 0))?;
        let mut process = PROCESS_INFORMATION::default();
        let result = checked(CreateProcessAsUserW(
            token.as_raw_handle(),
            wide(paths.app()).as_ptr(),
            wide(format!("\"{}\" --startup", paths.app().display())).as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_UNICODE_ENVIRONMENT | NORMAL_PRIORITY_CLASS,
            env,
            wide(&paths.product).as_ptr(),
            &startup,
            &mut process,
        ));
        DestroyEnvironmentBlock(env);
        result?;
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
        Ok(())
    }
}
