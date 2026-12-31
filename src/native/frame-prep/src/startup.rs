//! Parse the installed Windows command line before the host initializes a UI,
//! opens a profile or consumes CLI input. Worker arguments stay with the caller.
use crate::cli;
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
};

fn client(route: &str, args: &[&str]) -> Value {
    let has = |key| args.contains(&key);
    // Match the first occurrence, including an explicitly empty value.
    let after = |key| {
        args.iter()
            .position(|arg| *arg == key)
            .map(|index| &args[index + 1..])
            .unwrap_or_default()
    };
    let wait = match after("--wait-for-process-exit") {
        [pid, ticks, ..] => pid
            .trim()
            .parse::<i32>()
            .ok()
            .zip(ticks.trim().parse::<i64>().ok()),
        _ => None,
    };
    let restart = match args {
        ["--restart-connected", target] if !target.trim().is_empty() => Some(target),
        _ => None,
    };
    let startup = has("--startup");
    let resume_update = has("--resume-update");
    let resume_restart = has("--resume-restart");
    let tray = startup || has("--machine-startup") || resume_update;
    json!({
        "route":route, "dataRoot":after("--data-root").first(),
        "language":after("--ui-language").first(), "restartTarget":restart,
        "waitPid":wait.map(|v| v.0), "waitTicks":wait.map(|v| v.1),
        "transaction":after("--update-transaction").first(), "ticket":after("--resume-update").first(),
        "hasTransaction":has("--update-transaction"), "resumeUpdate":resume_update,
        "startInTray":tray, "silent":tray || resume_restart, "adminSetup":has("--admin-setup"),
        "loopbackOnly":has("--loopback-only"), "startup":startup, "controllerOnly":has("--controller"),
        "enableSupport":has("--enable-support") || resume_update || resume_restart,
        "security":has("--security")
    })
}

fn setup_command(first: &str) -> bool {
    first.starts_with("--installer-")
        || first.starts_with("--support-")
        || matches!(
            first,
            "--restore-standby" | "--check-standby" | "--recover-update"
        )
}

fn plan(args: &[&str]) -> Value {
    // Never let a retired or malformed private request fall through to startup.
    let prefixed = |key: &str| {
        args.iter().any(|arg| {
            arg.get(..key.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(key))
        })
    };
    let route = match args {
        _ if prefixed("--trial-query")
            || prefixed("--trial-support-settings")
            || prefixed("--trial-maintenance-dialog") =>
        {
            "Reject"
        }
        ["--platform-service"] => "Service",
        ["--sync-support-preference"] => "SyncPreference",
        _ if prefixed("--sync-support-preference") => "Reject",
        ["--restore-standby"] => "Restore",
        ["--check-standby"] => "Preflight",
        ["--recover-update"] => "Recover",
        [
            "--installer-begin-upgrade"
            | "--installer-commit-upgrade"
            | "--installer-abort-upgrade",
            owner,
        ] => {
            return match owner.trim().parse::<i32>() {
                Ok(pid) => json!({"route":"Upgrade","pid":pid}),
                Err(_) => json!({"route":"Reject"}),
            };
        }
        ["--installer-check-upgrade"] | ["--installer-check-upgrade", _] => "CheckUpgrade",
        ["--support-refresh-launch", _, _] => "RefreshLaunch",
        ["--support-refresh-worker", _, _] => "RefreshWorker",
        [] | ["--controller"] => return client("Workspace", args),
        ["--local-request"] | ["--machine-startup", "--local-request"] => {
            return client("LocalWorkspace", args);
        }
        ["--startup"] => return client("Startup", args),
        ["--user-software", _] => "UserSoftware",
        ["--windows-sharing", _, _, _] => "WindowsSharing",
        ["--presence-tray", _] => "PresenceTray",
        ["--share-desktop", _] => "ShareDesktop",
        _ if args.contains(&"--unattended-agent") => "UnattendedAgent",
        ["--support-provision", _] => "Provision",
        ["--installer-provision-request", _] => "ProvisionRequest",
        ["--installer-ensure-support", _] => "EnsureSupport",
        ["--installer-shutdown"] => "Shutdown",
        ["--installer-user-cleanup"] => "UserCleanup",
        ["--installer-user-startup"] => "UserStartup",
        ["--support-uninstall"] => "Uninstall",
        ["--support-refresh"] => "Refresh",
        ["--support-refresh-launch", _] => "RefreshLaunch",
        ["--support-refresh-worker", _] => "RefreshWorker",
        [first, ..] if setup_command(first) => "Reject",
        ["--elevated-job", _] => "ElevatedJob",
        ["--ui-job", _] => "UiJob",
        ["cli", ..] => "Cli",
        _ => return client("RunClient", args),
    };
    json!({"route":route})
}

type Invoke = extern "system" fn(*const u8, usize, *mut c_void, Reply) -> i32;
type Reply = extern "system" fn(*mut c_void, *const u8, usize) -> i32;
type Cancel = extern "system" fn() -> i32;

// A reply is borrowed only while the host's UTF-8 array is pinned. In
// particular, no pointer into the managed heap survives a GC or an await.
extern "system" fn reply(slot: *mut c_void, data: *const u8, len: usize) -> i32 {
    if slot.is_null() || data.is_null() || !(1..=256 * 1024 * 1024).contains(&len) {
        return 0;
    }
    let Ok(value) =
        serde_json::from_slice::<Value>(unsafe { std::slice::from_raw_parts(data, len) })
    else {
        return 0;
    };
    unsafe { *slot.cast::<Option<Value>>() = Some(value) };
    1
}

fn call(invoke: Invoke, request: &Value) -> io::Result<Value> {
    let bytes = serde_json::to_vec(request)?;
    let mut result: Option<Value> = None;
    let status = invoke(bytes.as_ptr(), bytes.len(), (&raw mut result).cast(), reply);
    let response = result.ok_or_else(|| io::Error::other("Missing Windows response."))?;
    let kind = match status {
        0 => return Ok(response),
        1 => io::ErrorKind::Interrupted,
        2 => io::ErrorKind::PermissionDenied,
        _ => io::ErrorKind::Other,
    };
    Err(io::Error::new(
        kind,
        response
            .as_str()
            .unwrap_or("Windows operation failed.")
            .to_owned(),
    ))
}

fn restart_lock() -> io::Result<Option<OwnedHandle>> {
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    };
    // Keep the named object alive for the lifetime of the attended restart window.
    unsafe {
        let handle = CreateMutexW(
            std::ptr::null(),
            0,
            windows_sys::core::w!("Local\\RemoteDebugger.AttendedRestart"),
        );
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let created = GetLastError() != ERROR_ALREADY_EXISTS;
        Ok(created.then_some(OwnedHandle::from_raw_handle(handle)))
    }
}

fn exit(value: Value) -> io::Result<i32> {
    value
        .as_i64()
        .and_then(|code| i32::try_from(code).ok())
        .ok_or_else(|| io::Error::other("Invalid Windows exit code."))
}

type Operations<'a> = dyn Fn(&Value) -> io::Result<Value> + 'a;

fn run_client(p: &Value, installed: bool, invoke: &Operations<'_>) -> io::Result<i32> {
    let flag = |name: &str| p[name] == true;
    let action = |name: &str| invoke(&json!({"action":name}));
    let check = |name: &str| {
        action(name)?
            .as_bool()
            .ok_or_else(|| io::Error::other("Invalid Windows status."))
    };
    invoke(&json!({"action":"Initialize","plan":p}))?;
    if p["restartTarget"].is_string() {
        let Some(_restart) = restart_lock()? else {
            return Ok(2);
        };
        return exit(action("Restart")?);
    }
    if (flag("adminSetup") || (!flag("startInTray") && check("PendingAdmin")?))
        && !check("IsAdmin")?
        && (!check("PendingAdmin")? || !check("SetupAdmin")?)
    {
        return Ok(1);
    }
    if let (Some(pid), Some(ticks)) = (p["waitPid"].as_i64(), p["waitTicks"].as_i64()) {
        let error = crate::host_instance::wait_parent(pid as i32, ticks);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
    }
    let local = flag("loopbackOnly");
    let silent = flag("silent");
    let mut warning = None;
    if !local {
        match check("Relaunch") {
            Ok(true) => return Ok(0),
            Err(error) => warning = Some(error.to_string()),
            Ok(false) => {}
        }
        if flag("startup") && check("MachineReceiver")? {
            return Ok(0);
        }
    }
    if !check("Acquire")? {
        // A registered receiver may join a native GUI, but a personal login
        // shortcut must never surface an existing window.
        if silent {
            if warning.is_none() && check("Registered")? {
                return exit(action("Receiver")?);
            }
            return Ok(0);
        }
        if check("Activate")? {
            return Ok(0);
        }
        // The owner could have exited during activation.
        if !check("Acquire")? {
            return Ok(1);
        }
    }
    if !local {
        if installed && !silent {
            action("Tray")?;
        }
        if flag("hasTransaction") {
            if !p["transaction"].is_string() || !flag("resumeUpdate") {
                return Ok(2);
            }
            action("PrepareUpdate")?;
        } else {
            if check("ApplicationPath")? {
                if check("ReplacementPending")? {
                    return Ok(2);
                }
                action("FinalizeProfile")?;
            }
            if let Err(error) = action("Claim") {
                warning = Some(error.to_string());
            }
        }
    }
    exit(invoke(&json!({"action":"ShowWindow","warning":warning}))?)
}

fn run(
    request: cli::Request,
    invoke: &Operations<'_>,
    cancel: &dyn Fn() -> bool,
    emit: &dyn Fn(&str) -> bool,
) -> io::Result<i32> {
    let args: Vec<_> = request.args.iter().map(String::as_str).collect();
    let p = plan(&args);
    let Some(route) = p["route"].as_str() else {
        return Ok(2);
    };
    if args.first().is_some_and(|first| setup_command(first)) {
        return match route {
            "Reject" => Ok(2),
            _ => exit(invoke(&json!({"action":"Setup","plan":p}))?),
        };
    }
    match route {
        "Reject" => return Ok(2),
        "ElevatedJob" => return Ok(3), // Retired. Never dispatch to the host.
        "UiJob" => return crate::ui_job::execute(args[1]),
        "Cli" => {
            invoke(&json!({"action":"Cli"}))?;
            let (code, text) = cli::run(request, cancel, invoke);
            return Ok(if text.is_empty() || emit(&text) {
                code
            } else {
                2
            });
        }
        "Workspace" | "LocalWorkspace" | "Startup" => {
            let action = if route == "Startup" { "Tray" } else { route };
            if invoke(
                &json!({"action":action,"controllerOnly":p["controllerOnly"],"silent":p["silent"]}),
            )? == true
            {
                return Ok(0);
            }
        }
        "RunClient" => {}
        _ => return exit(invoke(&json!({"action":route,"pid":p["pid"]}))?),
    }
    run_client(&p, request.installed, invoke)
}

/// # Safety
/// The caller lends a JSON launch request and synchronous callbacks until
/// return. Each invoke must call its reply exactly once with the supplied slot
/// and may retain neither of them. All UI actions run on the calling STA.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_application_entry(
    input: *const u8,
    len: usize,
    setup_only: i32,
    invoke: Option<Invoke>,
    cancel: Option<Cancel>,
) -> i32 {
    let (Some(invoke), Some(cancel)) = (invoke, cancel) else {
        return 2;
    };
    if input.is_null() || !(1..=512 * 1024).contains(&len) {
        return 2;
    }
    let Ok(request) =
        serde_json::from_slice::<cli::Request>(unsafe { std::slice::from_raw_parts(input, len) })
    else {
        return 2;
    };
    if setup_only != 0
        && !request
            .args
            .first()
            .is_some_and(|first| setup_command(first))
    {
        return 2;
    }
    let host = crate::host_launch::Host::new(&request);
    run(
        request,
        &|value| host.operation(value, &|binding| call(invoke, binding)),
        &|| cancel() != 0,
        &rd_desktop_cli::console::write,
    )
    .unwrap_or(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_login_and_interactive_recovery_do_not_compete_for_the_workspace() {
        let run = |args: &[&str], expected: &[(&str, Value)]| {
            let mut steps = expected.iter();
            let callback = std::cell::RefCell::new(&mut steps);
            let result = run_client(&plan(args), false, &|request| {
                let (name, reply) = callback.borrow_mut().next().expect("unexpected operation");
                assert_eq!(request["action"], *name);
                Ok(reply.clone())
            });
            assert!(steps.next().is_none());
            result.unwrap()
        };
        assert_eq!(
            run(
                &["--machine-startup"],
                &[
                    ("Initialize", Value::Null),
                    ("Relaunch", json!(false)),
                    ("Acquire", json!(false)),
                    ("Registered", json!(true)),
                    ("Receiver", json!(0))
                ]
            ),
            0
        );
        assert_eq!(
            run(
                &["--loopback-only"],
                &[
                    ("Initialize", Value::Null),
                    ("PendingAdmin", json!(false)),
                    ("Acquire", json!(false)),
                    ("Activate", json!(false)),
                    ("Acquire", json!(true)),
                    ("ShowWindow", json!(0))
                ]
            ),
            0
        );
        assert_eq!(
            run(
                &["--update-transaction", "pending"],
                &[
                    ("Initialize", Value::Null),
                    ("PendingAdmin", json!(false)),
                    ("Relaunch", json!(false)),
                    ("Acquire", json!(true))
                ]
            ),
            2
        );
    }

    #[test]
    fn cli_never_enters_a_window_or_retries_a_failed_request() {
        let mut steps = ["Cli", "Remote"].into_iter();
        let calls = std::cell::RefCell::new(&mut steps);
        let request = cli::Request {
            args: ["cli", "upload", "--connection", "scope"]
                .map(String::from)
                .to_vec(),
            root: std::env::temp_dir(),
            installed: true,
        };
        let code = run(
            request,
            &|request| {
                let action = calls.borrow_mut().next().expect("unexpected retry");
                assert_eq!(request["action"], action);
                if action == "Cli" {
                    return Ok(Value::Null);
                }
                assert_eq!(request["job"]["connection"], "scope");
                assert_eq!(request["request"]["action"], "load");
                Err(io::ErrorKind::PermissionDenied.into())
            },
            &|| false,
            &|text| {
                assert_eq!(
                    serde_json::from_str::<Value>(text).unwrap()["error"],
                    "access_denied"
                );
                true
            },
        );
        assert_eq!(code.unwrap(), 2);
        assert!(steps.next().is_none());
    }

    #[test]
    fn setup_routes_are_exact_and_never_open_a_workspace() {
        extern "system" fn accept(
            data: *const u8,
            len: usize,
            slot: *mut c_void,
            reply: Reply,
        ) -> i32 {
            let bytes = unsafe { std::slice::from_raw_parts(data, len) };
            if serde_json::from_slice::<Value>(bytes).ok()
                == Some(json!({"action":"Setup","plan":{"route":"Upgrade","pid":42}}))
            {
                return 1 - reply(slot, b"0".as_ptr(), 1);
            }
            -1
        }
        extern "system" fn cancel() -> i32 {
            0
        }
        let bootstrap = |args: &[&str]| {
            let input =
                json!({"args":args,"root":std::env::temp_dir(),"installed":false}).to_string();
            unsafe {
                rd_application_entry(input.as_ptr(), input.len(), 1, Some(accept), Some(cancel))
            }
        };
        assert_eq!(bootstrap(&["--installer-begin-upgrade", "42"]), 0);
        assert_eq!(bootstrap(&["--installer-begin-upgrade", "bad"]), 2);
        assert_eq!(bootstrap(&["cli", "help"]), 2);
        assert_eq!(bootstrap(&["--platform-service"]), 2);
        assert_eq!(bootstrap(&[]), 2);
        assert_eq!(plan(&["--platform-service"])["route"], "Service");
        let retired = cli::Request {
            args: vec!["--elevated-job".into(), "ignored".into()],
            root: std::env::temp_dir(),
            installed: true,
        };
        assert_eq!(
            run(retired, &|_| unreachable!(), &|| false, &|_| unreachable!()).unwrap(),
            3
        );
        assert_eq!(
            plan(&["--installer-begin-upgrade", "42"]),
            json!({"route":"Upgrade","pid":42})
        );
        assert_eq!(
            plan(&["--installer-abort-upgrade", "bad"])["route"],
            "Reject"
        );
        assert_eq!(plan(&["--support-uninstall", "extra"])["route"], "Reject");
        assert_eq!(plan(&["--recover-update"])["route"], "Recover");
        assert_eq!(
            plan(&["--support-provision", "--unattended-agent"])["route"],
            "UnattendedAgent"
        );
        assert_eq!(
            plan(&["--support-refresh-worker", "pipe", "update"])["route"],
            "RefreshWorker"
        );
    }

    #[test]
    fn narrow_workspace_and_worker_routes_keep_their_precedence() {
        assert_eq!(plan(&[])["route"], "Workspace");
        assert_eq!(plan(&["--controller"])["route"], "Workspace");
        assert_eq!(plan(&["--local-request"])["route"], "LocalWorkspace");
        let cold = plan(&["--machine-startup", "--local-request"]);
        assert_eq!(cold["route"], "LocalWorkspace");
        assert_eq!(cold["silent"], true);
        assert_eq!(
            plan(&["--startup", "--data-root", "private", "--local-request"])["route"],
            "RunClient"
        );
        assert_eq!(
            plan(&["--controller", "--data-root", "other"])["route"],
            "RunClient"
        );
        assert_eq!(plan(&["--startup"])["route"], "Startup");
        assert_eq!(
            plan(&["cli", "--TRIAL-SUPPORT-SETTINGS=on"])["route"],
            "Reject"
        );
        assert_eq!(
            plan(&["--sync-support-preference", "on"])["route"],
            "Reject"
        );
        assert_eq!(
            plan(&["--share-desktop", "--unattended-agent"])["route"],
            "ShareDesktop"
        );
        assert_eq!(
            plan(&["--ui-job", "--unattended-agent"])["route"],
            "UnattendedAgent"
        );
        assert_eq!(plan(&["cli", "connected", "--worker"])["route"], "Cli");
    }

    #[test]
    fn startup_preserves_first_values_missing_tickets_and_parent_identity() {
        let p = plan(&[
            "--ui-language",
            "fr",
            "--data-root",
            "",
            "--data-root",
            "other",
            "--wait-for-process-exit",
            "42",
            "638842200000000001",
            "--resume-restart",
            "--update-transaction",
        ]);
        assert_eq!(p["language"], "fr");
        assert_eq!(p["dataRoot"], "");
        assert_eq!(p["waitPid"], 42);
        assert_eq!(p["waitTicks"], 638842200000000001_i64);
        assert_eq!(p["hasTransaction"], true);
        assert!(p["transaction"].is_null());
        assert_eq!(p["silent"], true);
        assert_eq!(p["startInTray"], false);
        assert_eq!(p["enableSupport"], true);
        let p = plan(&["--update-transaction", "next", "--resume-update"]);
        assert_eq!(p["resumeUpdate"], true);
        assert_eq!(p["startInTray"], true);
        assert!(p["ticket"].is_null());
    }
}
