//! Service and application lifecycle for a verified local release transaction.
//! No external command, account, executable path or service name is accepted.
use crate::{checked, legacy, require, security, storage::Paths, wide};
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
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
        CloseHandle, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_SERVICE_DOES_NOT_EXIST,
        ERROR_SERVICE_EXISTS, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::ToolHelp::*,
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        Registry::*,
        RemoteDesktop::*,
        SystemInformation::GetSystemDirectoryW,
        Threading::*,
    },
    UI::WindowsAndMessaging::*,
};

const BROKER: &str = "RemoteDebuggerSupport";
const STANDBY: &str = "RemoteDebuggerStandby";

fn read_key(key: &str, field: &str, flags: u32) -> io::Result<String> {
    let mut buffer = vec![0u16; 32768];
    let mut length = (buffer.len() * 2) as u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(key).as_ptr(),
            wide(field).as_ptr(),
            flags,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut length,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    require(length >= 2 && length % 2 == 0 && length as usize <= buffer.len() * 2)?;
    String::from_utf16(&buffer[..length as usize / 2 - 1])
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

fn registered(name: &str, command: &str) -> io::Result<bool> {
    let key = format!(r"SYSTEM\CurrentControlSet\Services\{name}");
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut kind = 0u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(&key).as_ptr(),
            wide("Type").as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut kind).cast(),
            &mut 4,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(kind == ServiceType::OWN_PROCESS.bits()
        && read_key(&key, "ObjectName", flags)?.eq_ignore_ascii_case("LocalSystem")
        && read_key(&key, "ImagePath", flags)?.eq_ignore_ascii_case(command))
}

pub fn standby(paths: &Paths) -> io::Result<bool> {
    let exe = paths.support.join("RemoteDebugger.Standby.exe");
    match registered(STANDBY, &format!("\"{}\"", exe.display())) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result,
    }
}

fn command(paths: &Paths) -> String {
    format!("\"{}\" --platform-service", paths.broker().display())
}

fn broker(paths: &Paths, access: ServiceAccess) -> io::Result<Option<Service>> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(io::Error::other)?;
    match manager.open_service(BROKER, ServiceAccess::QUERY_STATUS | access) {
        Ok(service) => {
            if !access.is_empty() {
                require(registered(BROKER, &command(paths))?)?;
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

/// Only explicit signed repair restores the one existing support registration.
/// The registered user may query/start it, never stop or reconfigure it.
pub fn configure(paths: &Paths, user: &security::Registration) -> io::Result<()> {
    let mut buffer = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    require(len > 0 && len < buffer.len())?;
    let sc = PathBuf::from(OsString::from_wide(&buffer[..len])).join("sc.exe");
    let run = |action: &str, args: &[&str]| -> io::Result<()> {
        let status = Command::new(&sc)
            .args([action, BROKER])
            .args(args)
            .current_dir(sc.parent().unwrap())
            .creation_flags(CREATE_NO_WINDOW)
            .output()?
            .status;
        require(
            status.success()
                || (action == "create" && status.code() == Some(ERROR_SERVICE_EXISTS as i32)),
        )
    };
    let mode = if standby(paths)? { "demand" } else { "auto" };
    let image = command(paths);
    let params = [
        "type=",
        "own",
        "binPath=",
        &image,
        "start=",
        mode,
        "obj=",
        "LocalSystem",
        "DisplayName=",
        "Remote Debugger support",
    ];
    run("create", &params)?;
    run("config", &params)?;
    run(
        "description",
        &[
            "Remote Debugger signed-out support, desktop handoff, maintenance, and transactional updates.",
        ],
    )?;
    run("sidtype", &["unrestricted"])?;
    run(
        "failure",
        &[
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/15000//",
        ],
    )?;
    let full = "CCDCLCSWRPWPDTLOCRSDRCWDWO";
    run(
        "sdset",
        &[&format!(
            "D:(A;;{full};;;SY)(A;;{full};;;BA)(A;;CCLCRPRC;;;{})(A;;CCLC;;;IU)",
            user.sid
        )],
    )?;
    require(registered(BROKER, &image)?)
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

fn desktop_process(paths: &Paths, id: u32, stop: bool) -> io::Result<bool> {
    let process = match open_process(id, stop) {
        Ok(p) => p,
        Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => return Ok(false),
        Err(e) => return Err(e),
    };
    if exited(&process, 0)? || !image(&process, paths.app())? {
        return Ok(false);
    }
    if stop {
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
    let mut running = false;
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        checked(Process32FirstW(snapshot.as_raw_handle(), &mut entry))?;
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(entry.szExeFile.len());
            if OsString::from_wide(&entry.szExeFile[..end])
                .eq_ignore_ascii_case("RemoteDebugger.exe")
            {
                running |= desktop_process(paths, entry.th32ProcessID, stop)?;
            }
            if Process32NextW(snapshot.as_raw_handle(), &mut entry) == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                    return Err(error);
                }
                break;
            }
        }
    }
    Ok(running)
}

pub fn starts_at_sign_in(user: &security::Registration) -> bool {
    let key = format!(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{}",
        user.sid
    );
    read_key(&key,"ProfileImagePath",RRF_RT_REG_SZ|RRF_RT_REG_EXPAND_SZ).is_ok_and(|profile|{
        Path::new(&profile).join(r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\Remote Debugger.lnk").is_file()
    })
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
