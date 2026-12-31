//! Launch and lifetime of the two broker-backed receiver processes. Pipe
//! ownership is proved by the signed broker. No launch switch proves access.
use crate::{host_launch::application_path, startup::single_instance};
use serde_json::{Value, json};
use std::{io, path::Path};
use windows_sys::Win32::System::{
    RemoteDesktop::ProcessIdToSessionId, Threading::GetCurrentProcess,
};

type Invoke<'a> = dyn Fn(&Value) -> io::Result<Value> + 'a;

pub(crate) fn candidate(args: &[String], root: &Path) -> bool {
    let [startup, flag, requested, local] = args else {
        return false;
    };
    startup == "--startup"
        && flag == "--data-root"
        && local == "--local-request"
        && !requested.trim().is_empty()
        && root
            .as_os_str()
            .eq_ignore_ascii_case(std::ffi::OsStr::new(requested))
}

fn parent() -> io::Result<i32> {
    // PROCESS_BASIC_INFORMATION contains six native-width fields, including
    // UniqueProcessId and InheritedFromUniqueProcessId as its final two.
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process: *mut std::ffi::c_void,
            kind: u32,
            info: *mut usize,
            size: u32,
            written: *mut u32,
        ) -> i32;
    }
    let mut fields = [0usize; 6];
    let size = size_of_val(&fields) as u32;
    let mut written = 0;
    // SAFETY: pseudo-handle for this process and a fixed output buffer.
    if unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            0,
            fields.as_mut_ptr(),
            size,
            &mut written,
        )
    } != 0
        || written != size
        || fields[4] != std::process::id() as usize
        || fields[5] == 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    i32::try_from(fields[5]).map_err(|_| io::ErrorKind::PermissionDenied.into())
}

pub(crate) fn registered(installed: bool, invoke: &Invoke<'_>) -> io::Result<i32> {
    if !installed
        || !application_path(&rd_local_api::product()?)
        || invoke(&json!({"action":"ReceiverParent","pid":parent()?}))? != true
    {
        return Ok(3);
    }
    let slot = format!("{}.RegisteredReceiver", rd_local_api::desktop_mutex()?);
    let Some(_owner) = single_instance(&slot)? else {
        return Ok(0);
    };
    // Keep the slot while claiming, while serving and through agent disposal.
    let access = invoke(&json!({"action":"ReceiverAccess"}))?;
    if access["protected"] != true
        || access["removed"] != false
        || !(access["admin"] == false || access["admin"] == true && access["maintenance"] == true)
        || access["pending"] != false
    {
        return Ok(3);
    }
    if invoke(&json!({"action":"ReceiverClaim"}))? != true {
        return Ok(3);
    }
    Ok(if invoke(&json!({"action":"ReceiverNotice"}))? == true {
        0
    } else {
        3
    })
}

// Only a broker-owned pipe for this exact user process can host the
// registered receiver. Reject handoffs and any other transport capabilities.
#[unsafe(no_mangle)]
pub extern "system" fn rd_registered_transport(session: i32, network_pid: i32, facts: u32) -> i32 {
    const OWNED: u32 = 1;
    const MATCHING_PROCESS: u32 = 2;
    const USER: u32 = 4;
    i32::from(session > 0 && network_pid > 0 && facts == (OWNED | MATCHING_PROCESS | USER))
}

pub(crate) fn unattended(args: &[&str], installed: bool, invoke: &Invoke<'_>) -> io::Result<i32> {
    if args.contains(&"--update-transaction") {
        return Ok(2);
    }
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0
        || session > i32::MAX as u32
        || (session == 0) != args.contains(&"--console-presence")
        || !application_path(&rd_local_api::product()?)
    {
        return Ok(3);
    }
    let desktop = args.contains(&"--service-desktop");
    if session == 0 && desktop {
        return Ok(3);
    }
    let code = invoke(&json!({"action":"WorkerAttach","session":session,"desktop":desktop}))?;
    match code.as_i64() {
        Some(0) => Ok(0),
        Some(3) => Ok(3),
        Some(1) => {
            if desktop {
                // Yield shutdown priority only after the broker authenticated this worker.
                unsafe {
                    windows_sys::Win32::System::Threading::SetProcessShutdownParameters(0x100, 0);
                }
            }
            supervise(session == 0, installed, invoke)
        }
        _ => Ok(2),
    }
}

fn supervise(presence: bool, installed: bool, invoke: &Invoke<'_>) -> io::Result<i32> {
    #[derive(serde::Deserialize)]
    struct State {
        stopped: bool,
        connected: bool,
        listening: bool,
        paired: bool,
    }
    let step =
        |request: Value| -> io::Result<State> { Ok(serde_json::from_value(invoke(&request)?)?) };
    let mut state = step(json!({"action":"WorkerStart"}))?;
    loop {
        if state.stopped {
            return Ok(0);
        }
        let watch = presence && state.connected;
        if !(watch || presence && installed) {
            state = step(json!({"action":"WorkerWait"}))?;
        }
        if state.stopped || presence && !state.listening && !state.paired {
            return Ok(0);
        }
        state = step(json!({"action":"WorkerPublish","watch":watch}))?;
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_handoff_plan(facts: u32) -> i32 {
    let presence = facts & 1 != 0;
    let ready = presence && facts & 14 == 6;
    let watch = facts & 16 != 0;
    let delay = if watch {
        if facts & 32 != 0 { 25 } else { 150 }
    } else if presence && facts & 64 != 0 {
        1000
    } else {
        0
    };
    (delay << 2) | i32::from(ready) | (i32::from(presence && watch && facts & 128 != 0) << 1)
}

#[repr(C)]
#[derive(Default)]
pub struct Notice {
    idle: i64,
    next_check: i64,
    notified: i64,
}

const QUIT: i32 = 1;
const CLEAR: i32 = 2;
const SHOW: i32 = 4;
const CHECK: i32 = 8;

/// # Safety
/// The UI thread owns state and lends it exclusively for a single timer tick.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_receiver_notice(
    state: &mut Notice,
    now: i64,
    started: i64,
    facts: u32,
) -> i32 {
    const CURRENT: u32 = 1;
    const PAIRED: u32 = 2;
    const BUSY: u32 = 4;
    const CHECKING: u32 = 8;
    const CONNECTED: u32 = 16;
    const READY: u32 = 32;
    const UPDATING: u32 = 64;
    let checking = facts & CHECKING != 0;
    if facts & CURRENT == 0 {
        return QUIT;
    }
    if facts & (PAIRED | BUSY) != 0 {
        state.idle = 0;
    } else if state.idle == 0 {
        state.idle = now;
    } else if !checking && now.saturating_sub(state.idle) >= 10_000 {
        return QUIT;
    }
    let changed = started != state.notified;
    let mut actions = if changed || facts & PAIRED == 0 {
        CLEAR
    } else {
        0
    };
    if changed
        && started > 0
        && facts & (PAIRED | CONNECTED | READY | UPDATING) == PAIRED | CONNECTED | READY
    {
        state.notified = started;
        actions |= SHOW;
    }
    if !checking && now >= state.next_check {
        state.next_check = now.saturating_add(3000);
        actions |= CHECK;
    }
    actions
}

// Called only after bootstrap server verification. The broker must have
// selected this exact interactive user and process. A machine-approved share
// still checks consent again immediately before releasing the data pipe.
#[unsafe(no_mangle)]
pub extern "system" fn rd_attended_request(
    session: i32,
    expected_session: i32,
    pid: i32,
    facts: u32,
) -> i32 {
    const SAME_USER: u32 = 1;
    const LOCAL_USER: u32 = 2;
    const MACHINE: u32 = 4;
    const ENABLED: u32 = 8;
    const APPROVED: u32 = 16;
    if session <= 0
        || session != expected_session
        || pid as u32 != std::process::id()
        || facts & (SAME_USER | LOCAL_USER) != SAME_USER | LOCAL_USER
        || facts & !31 != 0
    {
        return 0;
    }
    if facts & MACHINE != 0 {
        return if facts & ENABLED != 0 { 3 } else { 0 };
    }
    if facts & APPROVED == 0 { 1 } else { 2 }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_attended_wait(machine: i32, current: extern "system" fn() -> i32) -> i64 {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let limit = Duration::from_secs(if machine == 1 { 15 } else { 4 });
    while start.elapsed() < limit && current() == 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    start.elapsed().as_millis() as i64
}

// A visible share may pause over a local Windows prompt, but no request is
// authorized there. Loss of the verified pipe or active user always ends it.
#[unsafe(no_mangle)]
pub extern "system" fn rd_attended_state(facts: u32) -> i32 {
    const UNLOCKED: u32 = 1;
    const DEFAULT: u32 = 2;
    const CONSENT: u32 = 4;
    const ESTABLISHED: u32 = 8;
    const STOPPED: u32 = 16;
    if facts & STOPPED != 0 || facts & UNLOCKED == 0 || facts & (ESTABLISHED | DEFAULT) == 0 {
        return 0;
    }
    if facts & CONSENT == 0 {
        return 1;
    }
    if facts & DEFAULT == 0 {
        return 2;
    }
    3
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registered_launch_needs_exact_arguments_and_a_bound_transport() {
        let args =
            ["--startup", "--data-root", "C:\\Profile", "--local-request"].map(str::to_owned);
        assert!(candidate(&args, Path::new("c:\\PROFILE")));
        assert!(!candidate(&args, Path::new("c:\\profile2")));
        assert!(!candidate(&args[..3], Path::new("C:\\Profile")));
        for mask in 0..128 {
            assert_eq!(rd_registered_transport(1, 7, mask), i32::from(mask == 7));
        }
        assert_eq!(rd_registered_transport(0, 7, 7), 0);
        assert_eq!(rd_registered_transport(1, 0, 7), 0);
    }
    #[test]
    fn receiver_shows_once_per_session_and_health_checks_do_not_reset_idle() {
        let mut state = Notice::default();
        let mut tick =
            |now, start, flags| unsafe { rd_receiver_notice(&mut state, now, start, flags) };
        assert_eq!(tick(1, 17, 115), CLEAR | CHECK);
        assert_eq!(tick(2, 17, 51), CLEAR | SHOW);
        assert_eq!(tick(3, 17, 51), 0);
        assert_eq!(tick(4, 18, 51), CLEAR | SHOW);
        assert_eq!(tick(5, 0, 1), CLEAR);
        assert_eq!(tick(10_005, 0, 9), CLEAR);
        assert_eq!(tick(10_006, 0, 1), QUIT);
    }
    #[test]
    fn attended_share_pauses_over_prompts_and_stops_on_lock_or_revocation() {
        let pid = std::process::id() as i32;
        assert_eq!(rd_attended_request(2, 2, pid, 3), 1);
        assert_eq!(rd_attended_request(2, 2, pid, 19), 2);
        assert_eq!(rd_attended_request(2, 2, pid, 15), 3);
        for (session, process, facts) in [
            (0, pid, 3),
            (1, pid, 3),
            (2, 0, 3),
            (2, pid, 7),
            (2, pid, 1),
            (2, pid, 2),
        ] {
            assert_eq!(rd_attended_request(2, session, process, facts), 0);
        }
        assert_eq!(rd_attended_state(7), 3);
        assert_eq!(rd_attended_state(5), 0);
        assert_eq!(rd_attended_state(13), 2);
        assert_eq!(rd_attended_state(15), 3);
        assert_eq!(rd_attended_state(11), 1);
        assert_eq!(rd_attended_state(14), 0);
        assert_eq!(rd_attended_state(31), 0);
    }
    #[test]
    fn broker_owns_presence_wait_and_worker_never_restarts_a_stopped_listener() {
        assert_eq!(rd_handoff_plan(7 | 64), 4001);
        assert_eq!(rd_handoff_plan(7 | 8 | 16 | 32 | 128), 102);
        let mut expected = ["WorkerStart", "WorkerPublish"].into_iter();
        let steps = std::cell::RefCell::new(&mut expected);
        assert_eq!(
            supervise(true, true, &|q| {
                assert_eq!(q["action"], steps.borrow_mut().next().unwrap());
                Ok(
                    json!({"listening":q["action"]=="WorkerStart","stopped":false,
                    "paired":false,"connected":false}),
                )
            })
            .unwrap(),
            0
        );
        assert!(expected.next().is_none());
        assert!(supervise(false, false, &|_| Ok(json!({}))).is_err());
    }
}
