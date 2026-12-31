//! Receiver resource samples. The host retains its two independent cache locks,
//! cancellation checks, DTOs and the authenticated support request.
use std::{collections::HashMap, mem::size_of, ptr, time::Instant};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        Diagnostics::ToolHelp::*, Performance::*, ProcessStatus::*, SystemInformation::*,
        Threading::*,
    },
    UI::WindowsAndMessaging::*,
};

#[derive(Clone, Copy, Default)]
struct Cpu {
    start: u64,
    ticks: u64,
}

fn ticks(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}
fn process_usage(previous: Option<Cpu>, current: Cpu, ms: f64, processors: i32) -> Option<f64> {
    let old = previous?;
    if old.start == 0 || old.start != current.start || !(ms > 0. && ms <= 15000.) || processors <= 0
    {
        return None;
    }
    let cpu = current.ticks.checked_sub(old.ticks)? as f64 / 10000.;
    Some((cpu / ms / f64::from(processors) * 100.).clamp(0., 100.))
}

#[derive(Default)]
pub struct Processes {
    last: Option<Instant>,
    before: HashMap<u32, Cpu>,
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn timing(pid: u32) -> Result<(Cpu, usize), u32> {
    let mut time = [FILETIME::default(); 4];
    let mut memory = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe {
        // No driver, debug privilege, elevated helper or VM-read fallback.
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return Err(GetLastError());
        }
        let handle = Handle(handle);
        let [start, end, kernel, user] = &mut time;
        if GetProcessTimes(handle.0, start, end, kernel, user) == 0
            || K32GetProcessMemoryInfo(handle.0, &mut memory, memory.cb) == 0
        {
            return Err(GetLastError());
        }
        Ok((
            Cpu {
                start: ticks(*start),
                ticks: ticks(*kernel).saturating_add(ticks(*user)),
            },
            memory.WorkingSetSize,
        ))
    }
}

unsafe extern "system" fn main_windows(window: HWND, data: LPARAM) -> i32 {
    unsafe {
        if IsWindowVisible(window) != 0 && GetWindow(window, GW_OWNER).is_null() {
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            // EnumWindows calls synchronously, in top-level window order.
            let by_pid = &mut *(data as *mut HashMap<u32, HWND>);
            by_pid.entry(pid).or_insert(window);
        }
    }
    1
}

fn window_info(pid: u32, window: Option<&HWND>) -> (Vec<u16>, i32) {
    let Some(&hwnd) = window else {
        return (vec![], -1);
    };
    unsafe {
        let mut current = 0;
        GetWindowThreadProcessId(hwnd, &mut current);
        if pid != current {
            return (vec![], -1);
        }
        let length = GetWindowTextLengthW(hwnd).clamp(0, 32767) + 1;
        let mut title = vec![0; length as usize];
        let count = GetWindowTextW(hwnd, title.as_mut_ptr(), length);
        title.truncate(count.max(0) as usize);
        // Same WM_NULL responsiveness probe used by Process.Responding.
        let responding =
            SendMessageTimeoutW(hwnd, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, 5000, ptr::null_mut()) != 0;
        GetWindowThreadProcessId(hwnd, &mut current);
        if current == pid {
            (title, i32::from(responding))
        } else {
            (vec![], -1)
        }
    }
}

struct Row {
    pid: u32,
    name: Vec<u16>,
    cpu: Cpu,
    memory: usize,
    title: Vec<u16>,
    responding: i32,
    reason: i32,
}

fn process_name(pid: u32, exe: &[u16]) -> Vec<u16> {
    if pid == 0 {
        return "Idle".encode_utf16().collect();
    }
    let mut name = &exe[..exe.iter().position(|&x| x == 0).unwrap_or(exe.len())];
    if name.len() > 4
        && name[name.len() - 4..]
            .iter()
            .zip(b".exe")
            .all(|(&c, &e)| c < 128 && (c as u8).to_ascii_lowercase() == e)
    {
        name = &name[..name.len() - 4];
    }
    name.to_vec()
}

pub(super) fn main_window_handles() -> HashMap<u32, HWND> {
    let mut windows = HashMap::<u32, HWND>::new();
    unsafe { EnumWindows(Some(main_windows), ptr::from_mut(&mut windows) as LPARAM) };
    windows
}

fn snapshot() -> Result<Vec<Row>, u32> {
    let mut rows = Vec::new();
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return Err(GetLastError());
        }
        let handle = Handle(handle);
        let windows = main_window_handles();
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(handle.0, &mut e);
        while more != 0 {
            let pid = e.th32ProcessID;
            let name = process_name(pid, &e.szExeFile);
            let mut row = Row {
                pid,
                name,
                cpu: Cpu::default(),
                memory: 0,
                title: Vec::new(),
                responding: -1,
                reason: 0,
            };
            match timing(pid) {
                Ok((cpu, memory)) => {
                    row.cpu = cpu;
                    row.memory = memory;
                    (row.title, row.responding) = window_info(pid, windows.get(&pid));
                }
                Err(ERROR_INVALID_PARAMETER) if pid != 0 => row.reason = 2,
                Err(_) => row.reason = 1,
            }
            rows.push(row);
            more = Process32NextW(handle.0, &mut e);
        }
        let status = GetLastError();
        if status != ERROR_NO_MORE_FILES && status != ERROR_SUCCESS {
            return Err(status);
        }
    }
    Ok(rows)
}

type Visit =
    extern "system" fn(u32, *const u16, i32, u64, f64, usize, *const u16, i32, i32, i32) -> i32;

#[unsafe(no_mangle)]
pub extern "system" fn rd_process_open() -> *mut Processes {
    Box::into_raw(Box::default())
}

/// # Safety
/// Return the unique sampler once, after all calls have finished.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_process_close(state: *mut Processes) {
    if !state.is_null() {
        unsafe { drop(Box::from_raw(state)) };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_process_sample(
    state: &mut Processes,
    processors: i32,
    visit: Visit,
    elapsed: &mut f64,
) -> u32 {
    let rows = match snapshot() {
        Ok(v) => v,
        Err(e) => return e,
    };
    let now = Instant::now();
    *elapsed = state
        .last
        .map_or(0., |last| now.duration_since(last).as_secs_f64() * 1000.);
    let mut next = HashMap::with_capacity(rows.len());
    for r in rows {
        let usage = process_usage(
            state.before.get(&r.pid).copied(),
            r.cpu,
            *elapsed,
            processors,
        );
        if visit(
            r.pid,
            r.name.as_ptr(),
            r.name.len() as i32,
            r.cpu.start,
            usage.unwrap_or(-1.),
            r.memory,
            r.title.as_ptr(),
            r.title.len() as i32,
            r.responding,
            r.reason,
        ) != 0
        {
            return ERROR_CANCELLED;
        }
        if r.reason == 0 {
            next.insert(r.pid, r.cpu);
        }
    }
    state.before = next;
    state.last = Some(now);
    0
}

#[derive(Default)]
struct Engines(HashMap<String, f64>);
impl Engines {
    fn add(&mut self, name: &str, value: f64) {
        if !value.is_finite() || value < 0. {
            return;
        }
        let Some(start) = name.find("luid_") else {
            return;
        };
        let key = &name[start..];
        for (physical, _) in key.match_indices("_phys_") {
            if physical <= 5 {
                continue;
            }
            let Some((adapter, engine)) = key[physical + 6..].split_once("_eng_") else {
                continue;
            };
            let digits = engine.bytes().take_while(u8::is_ascii_digit).count();
            if adapter.is_empty() || !adapter.bytes().all(|n| n.is_ascii_digit()) || digits == 0 {
                continue;
            }
            // Add per-process shares of this engine. Independent engines run in parallel.
            let end = key.len() - engine.len() + digits;
            *self.0.entry(key[..end].to_owned()).or_default() += value;
            return;
        }
    }
    fn busiest(self) -> Option<f64> {
        self.0
            .into_values()
            .reduce(f64::max)
            .map(|v| v.clamp(0., 100.))
    }
}

fn gpu_usage(counter: PDH_HCOUNTER) -> Option<f64> {
    let (mut bytes, mut count) = (0, 0);
    unsafe {
        if counter.is_null()
            || PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                ptr::null_mut(),
            ) != PDH_MORE_DATA
            || !(1..=2097152).contains(&bytes)
        {
            return None;
        }
        // PDH puts both the value table and all the UTF-16 instance names in this allocation.
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
        let rows = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, rows) != 0
            || bytes as usize > buffer.len() * 8
        {
            return None;
        }
        let n = (count as usize).min(bytes as usize / size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
        let start = rows as usize + n * size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        let end = rows as usize + bytes as usize;
        let mut engines = Engines::default();
        for row in std::slice::from_raw_parts(rows, n) {
            let at = row.szName as usize;
            if row.FmtValue.CStatus > 1 || at < start || at >= end || !row.szName.is_aligned() {
                continue;
            }
            let name = std::slice::from_raw_parts(row.szName, (end - at) / 2);
            if let Some(len) = name.iter().position(|&x| x == 0) {
                engines.add(
                    &String::from_utf16_lossy(&name[..len]),
                    row.FmtValue.Anonymous.doubleValue,
                );
            }
        }
        engines.busiest()
    }
}

#[derive(Clone, Copy)]
struct Times {
    idle: u64,
    total: u64,
}
impl Times {
    fn current() -> Option<Self> {
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        Some(Self {
            idle: ticks(idle),
            total: ticks(kernel).checked_add(ticks(user))?,
        })
    }
    fn usage(self, now: Self) -> Option<f64> {
        let idle = now.idle.checked_sub(self.idle)?;
        let total = now.total.checked_sub(self.total)?;
        (total > 0).then(|| (100. * (1. - idle as f64 / total as f64)).clamp(0., 100.))
    }
}

#[derive(Default)]
pub struct SystemSampler {
    query: PDH_HQUERY,
    disk: PDH_HCOUNTER,
    gpu: PDH_HCOUNTER,
    previous: Option<Times>,
}
impl Drop for SystemSampler {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_system_open() -> *mut SystemSampler {
    let mut state = Box::<SystemSampler>::default();
    unsafe {
        let mut query = ptr::null_mut();
        if PdhOpenQueryW(ptr::null(), 0, &mut query) == 0 {
            state.query = query;
            let add = |path| {
                let mut handle = ptr::null_mut();
                if PdhAddEnglishCounterW(query, path, 0, &mut handle) == 0 {
                    handle
                } else {
                    ptr::null_mut()
                }
            };
            state.disk = add(windows_sys::w!(r"\PhysicalDisk(_Total)\% Idle Time"));
            state.gpu = add(windows_sys::w!(r"\GPU Engine(*)\Utilization Percentage"));
            PdhCollectQueryData(query);
        }
    }
    Box::into_raw(state)
}

/// # Safety
/// Return the unique sampler once, after all calls have finished.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_system_close(state: *mut SystemSampler) {
    if !state.is_null() {
        unsafe { drop(Box::from_raw(state)) };
    }
}

#[repr(C)]
pub struct Totals {
    cpu: f64,
    disk: f64,
    gpu: f64,
    total: u64,
    available: u64,
    has_memory: i32,
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_system_sample(state: &mut SystemSampler, ms: f64, out: &mut Totals) {
    let now = Times::current();
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let has_memory = unsafe { GlobalMemoryStatusEx(&mut memory) };
    *out = Totals {
        cpu: -1.,
        disk: -1.,
        gpu: -1.,
        total: memory.ullTotalPhys,
        available: memory.ullAvailPhys,
        has_memory,
    };
    let collected = !state.query.is_null() && unsafe { PdhCollectQueryData(state.query) } == 0;
    if let Some(before) = state.previous.filter(|_| ms <= 15000.) {
        out.cpu = now.and_then(|t| before.usage(t)).unwrap_or(-1.);
        if collected {
            let mut idle = PDH_FMT_COUNTERVALUE::default();
            unsafe {
                if !state.disk.is_null()
                    && PdhGetFormattedCounterValue(
                        state.disk,
                        PDH_FMT_DOUBLE,
                        ptr::null_mut(),
                        &mut idle,
                    ) == 0
                    && idle.CStatus <= 1
                    && idle.Anonymous.doubleValue.is_finite()
                {
                    out.disk = (100. - idle.Anonymous.doubleValue).clamp(0., 100.);
                }
            }
            out.gpu = gpu_usage(state.gpu).unwrap_or(-1.);
        }
    }
    state.previous = now;
}

#[repr(C)]
#[derive(Default, Copy, Clone)]
pub struct Volume {
    total: u64,
    free: u64,
    ready: i32,
}

/// The host caches this list for 30 seconds. Drive letters are emitted in ascending order.
#[unsafe(no_mangle)]
pub extern "system" fn rd_volumes(out: &mut [Volume; 26], mask: &mut u32) -> u32 {
    use windows_sys::Win32::{
        Storage::FileSystem::{GetDiskFreeSpaceExW, GetLogicalDrives},
        System::Diagnostics::Debug::{
            GetThreadErrorMode, SEM_FAILCRITICALERRORS, SetThreadErrorMode,
        },
    };
    unsafe {
        *mask = GetLogicalDrives();
        if *mask == 0 {
            return GetLastError();
        }
        let mut old = 0;
        if SetThreadErrorMode(GetThreadErrorMode() | SEM_FAILCRITICALERRORS, &mut old) == 0 {
            return GetLastError();
        }
        for (i, v) in out.iter_mut().enumerate() {
            if (*mask & (1 << i)) == 0 {
                continue;
            }
            let root = [u16::from(b'A') + i as u16, 58, 92, 0];
            v.ready =
                GetDiskFreeSpaceExW(root.as_ptr(), &mut v.free, &mut v.total, ptr::null_mut());
        }
        SetThreadErrorMode(old, ptr::null_mut());
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_cpu_rejects_churn_resets_and_stale_samples() {
        let old = Cpu {
            start: 1,
            ticks: 10_000_000,
        };
        let now = Cpu {
            start: 1,
            ticks: 15_000_000,
        };
        assert_eq!(process_usage(Some(old), now, 1000., 2), Some(25.));
        assert_eq!(process_usage(None, now, 1000., 2), None);
        assert_eq!(
            process_usage(Some(old), Cpu { start: 2, ..now }, 1000., 2),
            None
        );
        assert_eq!(process_usage(Some(now), old, 1000., 2), None);
        assert_eq!(process_usage(Some(old), now, 15001., 2), None);
        assert_eq!(process_usage(Some(old), now, 0., 2), None);
        assert_eq!(String::from_utf16_lossy(&process_name(0, &[])), "Idle");
        let exe = "résumé.ExE\0garbage".encode_utf16().collect::<Vec<_>>();
        assert_eq!(String::from_utf16_lossy(&process_name(8, &exe)), "résumé");
    }

    #[test]
    fn system_idle_is_included_in_kernel_time() {
        let old = Times {
            idle: 100,
            total: 200,
        };
        assert_eq!(
            old.usage(Times {
                idle: 175,
                total: 300
            }),
            Some(25.)
        );
        assert_eq!(old.usage(old), None);
        assert_eq!(
            old.usage(Times {
                idle: 0,
                total: 300
            }),
            None
        );
    }

    #[test]
    fn gpu_uses_the_busiest_engine_across_processes() {
        let mut engines = Engines::default();
        engines.add("pid_2_luid_a_phys_0_eng_1_engtype_3D", 40.);
        engines.add("pid_3_luid_a_phys_0_eng_1_engtype_3D", 35.);
        engines.add("pid_2_luid_a_phys_1_eng_1_engtype_3D", 60.);
        engines.add("pid_2_luid_b_phys_0_eng_1_engtype_3D", 70.);
        engines.add("luid_a_phys_0_eng_1", f64::NAN);
        engines.add("luid_a_phys_0_eng_1", -10.);
        engines.add("luid_a_phys_0_eng_", 99.);
        assert_eq!(engines.busiest(), Some(75.));
        assert_eq!(Engines::default().busiest(), None);
    }
}
