//! Project the existing local resource samples into the controller protocol.
//! Process and system measurements keep independent one-second sample windows.
use super::*;
use rd_update_job::{digest, durable, pin_file};
use serde_json::{Value, json};
use std::{
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::{Security::TOKEN_QUERY, System::RemoteDesktop::ProcessIdToSessionId};

struct Sample<T> {
    at: Instant,
    end: String,
    value: Value,
    state: T,
}

struct System {
    counters: SystemSampler,
    volume_time: Instant,
    volumes: Value,
}

type ProcessState = (PathBuf, HashMap<u32, Cpu>);
static PROCESS: Mutex<Option<Sample<ProcessState>>> = Mutex::new(None);
static SYSTEM: Mutex<Option<Sample<System>>> = Mutex::new(None);

fn checked(current: &dyn Fn() -> bool) -> io::Result<()> {
    current()
        .then_some(())
        .ok_or(io::ErrorKind::Interrupted.into())
}

fn utc(value: OffsetDateTime) -> io::Result<String> {
    value.format(&Rfc3339).map_err(io::Error::other)
}

fn file_time(ticks: u64) -> Option<String> {
    let ticks = i128::from(ticks) - 116_444_736_000_000_000;
    utc(OffsetDateTime::from_unix_timestamp_nanos(ticks * 100).ok()?).ok()
}

fn processors() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

pub(crate) fn processes(root: &Path, current: &dyn Fn() -> bool) -> io::Result<Value> {
    checked(current)?;
    let mut slot = PROCESS.lock().map_err(|_| io::ErrorKind::Other)?;
    let previous = slot.as_ref().filter(|s| s.state.0 == root);
    if let Some(sample) = previous
        && sample.at.elapsed() < Duration::from_secs(1)
    {
        checked(current)?;
        return Ok(sample.value.clone());
    }
    let list = snapshot(current).map_err(|code| io::Error::from_raw_os_error(code as i32))?;
    let at = Instant::now();
    let end = utc(OffsetDateTime::now_utc())?;
    let ms = previous.map_or(0., |s| at.duration_since(s.at).as_secs_f64() * 1000.);
    let cpu_count = processors();
    let mut before = HashMap::with_capacity(list.len());
    let mut rows = Vec::with_capacity(list.len());
    for r in list {
        checked(current)?;
        let ok = r.reason == 0;
        let old = previous.and_then(|s| s.state.1.get(&r.pid)).copied();
        let usage = process_usage(old, r.cpu, ms, cpu_count as i32);
        if ok {
            before.insert(r.pid, r.cpu);
        }
        rows.push(json!({
            "pid":r.pid,
            "name": if r.name.is_empty() {"<unavailable>".into()} else {String::from_utf16_lossy(&r.name)},
            "startUtc": if ok {file_time(r.cpu.start)} else {None},
            "cpuPercentTotalMachine":usage,
            "workingSetBytes":ok.then_some(r.memory),
            "window":ok.then(||String::from_utf16_lossy(&r.title)),
            "responding":(r.responding>=0).then_some(r.responding!=0),
            "unavailableReason":match r.reason {0=>None,2=>Some("InvalidOperationException"),_=>Some("Win32Exception")}
        }));
    }
    let value = json!({"sampleStartUtc":previous.map_or(&end,|s|&s.end),"sampleEndUtc":end,
        "intervalMs":ms,"logicalProcessors":cpu_count,
        "cpuScale":"percent of total logical CPU capacity (0..100)","processes":rows});
    *slot = Some(Sample {
        at,
        end,
        value: value.clone(),
        state: (root.to_owned(), before),
    });
    Ok(value)
}

fn drives() -> io::Result<Value> {
    let mut rows = [Volume::default(); 26];
    let mut mask = 0;
    let code = volumes(&mut rows, &mut mask);
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(Value::Array(
        rows.into_iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(i, v)| {
                let ready = v.ready != 0;
                json!({"name":format!("{}:\\",(b'A'+i as u8) as char),"ready":ready,
                "totalBytes":ready.then_some(v.total),"freeBytes":ready.then_some(v.free)})
            })
            .collect(),
    ))
}

pub(crate) fn os() -> String {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    if unsafe { RtlGetVersion(&mut version) } == 0 {
        format!(
            "Microsoft Windows NT {}.{}.{}.0",
            version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber
        )
    } else {
        "Microsoft Windows NT".into()
    }
}

pub(crate) fn system(current: &dyn Fn() -> bool) -> io::Result<Value> {
    checked(current)?;
    let mut slot = SYSTEM.lock().map_err(|_| io::ErrorKind::Other)?;
    if let Some(sample) = slot.as_ref()
        && sample.at.elapsed() < Duration::from_secs(1)
    {
        checked(current)?;
        return Ok(sample.value.clone());
    }
    let at = Instant::now();
    let end = utc(OffsetDateTime::now_utc())?;
    let (start, ms, mut state) = if let Some(previous) = slot.take() {
        (
            previous.end,
            at.duration_since(previous.at).as_secs_f64() * 1000.,
            previous.state,
        )
    } else {
        (
            end.clone(),
            0.,
            System {
                counters: system_open(),
                volume_time: at,
                volumes: drives()?,
            },
        )
    };
    checked(current)?;
    if state.volume_time.elapsed() >= Duration::from_secs(30) {
        state.volumes = drives()?;
        state.volume_time = at;
    }
    let sample = system_sample(&mut state.counters, ms);
    let percent = |value: f64| (value >= 0.).then_some(value);
    let value = json!({"sampleStartUtc":start,"sampleEndUtc":end,"intervalMs":ms,
        "logicalProcessors":processors(),"cpuPercentTotalMachine":percent(sample.cpu),
        "physicalMemoryTotalBytes":(sample.has_memory!=0).then_some(sample.total),
        "physicalMemoryAvailableBytes":(sample.has_memory!=0).then_some(sample.available),
        "machine":rd_local_api::machine_name()?,"diskBusyPercent":percent(sample.disk),
        "gpuPercent":percent(sample.gpu),"volumes":state.volumes,"os":os(),
        "uptimeSeconds":unsafe { GetTickCount64() } / 1000});
    checked(current)?;
    *slot = Some(Sample {
        at,
        end,
        value: value.clone(),
        state,
    });
    Ok(value)
}

fn thread_count(pid: u32) -> io::Result<u32> {
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let handle = Handle(handle);
        let mut item = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(handle.0, &mut item);
        while more != 0 {
            if item.th32ProcessID == pid {
                return Ok(item.cntThreads);
            }
            more = Process32NextW(handle.0, &mut item);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

fn open_process(pid: u32) -> io::Result<Handle> {
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = Handle(raw);
    let mut session = 0;
    if pid == 0
        || unsafe { ProcessIdToSessionId(pid, &mut session) } == 0
        || session == 0
        || session != crate::wts::rd_console_active()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(process)
}

// Scope UI inspections and extended observations to visible, unelevated
// applications of the receiving account. Retain the handle across PID reuse.
fn own_window(process: &Handle, pid: u32) -> io::Result<HWND> {
    use crate::user_context::{account::unelevated_token_sid, standard_sid};
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    let denied = io::ErrorKind::PermissionDenied;
    let mut raw = ptr::null_mut();
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(denied.into());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let sid = unelevated_token_sid(&token).ok_or(denied)?;
    if standard_sid().as_ref() != Some(&sid) {
        return Err(denied.into());
    }
    let window = main_window_handles()
        .get(&pid)
        .copied()
        .ok_or(io::ErrorKind::NotFound)?;
    if unsafe { WaitForSingleObject(process.0, 0) } != WAIT_TIMEOUT {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(window)
}

pub(crate) fn visible_app(pid: u32) -> io::Result<(impl Fn() -> bool, HWND)> {
    let process = open_process(pid)?;
    let window = own_window(&process, pid)?;
    let current = move || {
        let mut owner = 0;
        unsafe {
            GetWindowThreadProcessId(window, &mut owner);
            owner == pid
                && IsWindowVisible(window) != 0
                && WaitForSingleObject(process.0, 0) == WAIT_TIMEOUT
        }
    };
    Ok((current, window))
}

fn observation_time(args: &Value) -> io::Result<u64> {
    let fields = args.as_object().ok_or(io::ErrorKind::InvalidInput)?;
    if fields
        .keys()
        .any(|k| !matches!(k.as_str(), "pid" | "expectedStartUtc" | "observeSeconds"))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    match args.get("observeSeconds") {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=30).contains(n))
            .ok_or(io::ErrorKind::InvalidInput.into()),
    }
}

fn observe(
    process: &Handle,
    pid: u32,
    seconds: u64,
    current: &dyn Fn() -> bool,
) -> io::Result<Value> {
    let _window = own_window(process, pid)?;
    let cpu = || {
        let mut times = [FILETIME::default(); 4];
        let [start, end, kernel, user] = &mut times;
        if unsafe { GetProcessTimes(process.0, start, end, kernel, user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ticks(*kernel).saturating_add(ticks(*user)))
    };
    let before = cpu()?;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let code = loop {
        checked(current)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        match unsafe { WaitForSingleObject(process.0, remaining.as_millis().min(125) as u32) } {
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                break Some(code);
            }
            WAIT_TIMEOUT if Instant::now() >= deadline => break None,
            WAIT_TIMEOUT => continue,
            _ => return Err(io::Error::last_os_error()),
        }
    };
    checked(current)?;
    Ok(
        json!({"elapsedMs":start.elapsed().as_millis(), "cpuMs":cpu()?.saturating_sub(before)/10000,
        "exited":code.is_some(), "exitCode":code}),
    )
}

pub(crate) fn process_info(
    pid: u32,
    args: &Value,
    current: &dyn Fn() -> bool,
) -> io::Result<Value> {
    checked(current)?;
    let seconds = observation_time(args)?;
    let process = open_process(pid)?;
    let mut path = vec![0; 32768];
    let mut length = path.len() as u32;
    let mut times = [FILETIME::default(); 4];
    unsafe {
        let [start, end, kernel, user] = &mut times;
        if QueryFullProcessImageNameW(process.0, 0, path.as_mut_ptr(), &mut length) == 0
            || GetProcessTimes(process.0, start, end, kernel, user) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    let started = file_time(ticks(times[0])).ok_or(io::ErrorKind::InvalidData)?;
    if args.get("expectedStartUtc").is_some_and(|s| s != &started) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..length as usize]));
    if !matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    durable::safe(&path)?;
    let file = pin_file(&path)?;
    let size = file.metadata()?.len();
    let version = rd_update_job::file_version(&path)
        .ok()
        .map(|[a, b, c, d]| format!("{a}.{b}.{c}.{d}"));
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or(io::ErrorKind::InvalidData)?;
    let threads = thread_count(pid)?;
    let responding = window_info(pid, main_window_handles().get(&pid)).1 != 0;
    checked(current)?;
    let hash = digest(file)?;
    checked(current)?;
    if unsafe { WaitForSingleObject(process.0, 0) } != WAIT_TIMEOUT {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut data = json!({"pid":pid,"name":name,"startUtc":started,"responding":responding,
        "threads":threads,"binary":{"path":path,"size":size,"sha256":hash,"fileVersion":version}});
    if seconds != 0 {
        data["observation"] = observe(&process, pid, seconds, current)?;
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_times_are_utc_and_cancellation_precedes_sampling() {
        assert_eq!(
            file_time(116_444_736_000_000_000).as_deref(),
            Some("1970-01-01T00:00:00Z")
        );
        assert!(system(&|| false).is_err());
        assert!(processes(Path::new("unused"), &|| false).is_err());
        assert!(process_info(1, &json!({}), &|| false).is_err());
        assert_eq!(observation_time(&json!({})).unwrap(), 0);
        assert_eq!(observation_time(&json!({"observeSeconds":30})).unwrap(), 30);
        assert!(observation_time(&json!({"pid":1,"observeSec":5})).is_err());
        for invalid in [json!(-1), json!(31), json!(true), json!("5")] {
            assert!(observation_time(&json!({"observeSeconds":invalid})).is_err());
        }
    }
}
