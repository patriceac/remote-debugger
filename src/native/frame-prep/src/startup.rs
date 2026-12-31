//! Parse the installed Windows command line before the host initializes a UI,
//! opens a profile or consumes CLI input. Worker arguments stay with the caller.
use crate::cli;
use serde_json::{Value, json};
use std::{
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
    let resume_restart = has("--resume-restart");
    let tray = startup || has("--machine-startup");
    json!({
        "route":route, "dataRoot":after("--data-root").first(),
        "language":after("--ui-language").first(), "restartTarget":restart,
        "waitPid":wait.map(|v| v.0), "waitTicks":wait.map(|v| v.1),
        "startInTray":tray, "silent":tray || resume_restart, "adminSetup":has("--admin-setup"),
        "loopbackOnly":has("--loopback-only"), "startup":startup, "controllerOnly":has("--controller"),
        "enableSupport":has("--enable-support") || resume_restart,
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
        // A standby installation cannot resume a remote replacement. Reject
        // stale task arguments before opening a profile or enabling support.
        _ if args.first() != Some(&"cli")
            && (prefixed("--update-transaction") || prefixed("--resume-update")) =>
        {
            "Reject"
        }
        ["--unattended-agent", "--console-presence"] => "NetworkWorker",
        _ if args.first() != Some(&"cli")
            && (prefixed("--unattended-agent")
                || prefixed("--console-presence")
                || prefixed("--service-desktop")
                || prefixed("--presence-tray")
                || prefixed("--share-desktop")
                || prefixed("--windows-sharing")) =>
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
        ["--support-provision", _] => "Provision",
        ["--installer-provision-request", _] => "ProvisionRequest",
        ["--installer-ensure-support", _] => "EnsureSupport",
        ["--installer-shutdown"] => "Shutdown",
        ["--installer-repair-lan"] => "RepairLan",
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

pub(super) fn single_instance(name: &str) -> io::Result<Option<OwnedHandle>> {
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    };
    // The returned handle keeps the slot reserved until this launch finishes.
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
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
        let Some(_restart) = single_instance(r"Local\RemoteDebugger.AttendedRestart")? else {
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
        // A broker-launched receiver uses its own slot. It must not acquire
        // the workspace mutex or open an invisible desktop when it wins a race
        // with the tray. Receiver verifies its parent again before claiming.
        if flag("startup") && warning.is_none() && check("Registered")? {
            return exit(action("Receiver")?);
        }
    }
    if !check("Acquire")? {
        // A personal login shortcut must not surface an existing window.
        if silent {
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
    exit(invoke(&json!({"action":"ShowWindow","warning":warning}))?)
}

pub(super) fn run(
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
        "UserSoftware" => return Ok(crate::user_software::execute(args[1])),
        "Cli" => {
            let mode = invoke(&json!({"action":"Cli"}))?;
            if mode.is_number() {
                // The verified viewer image consumed the CLI request and owns its output.
                return exit(mode);
            }
            let interactive = mode.as_bool().ok_or(io::ErrorKind::InvalidData)?;
            let (code, text) = cli::run(request, cancel, interactive);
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
                &["--startup", "--data-root", "registered", "--local-request"],
                &[
                    ("Initialize", Value::Null),
                    ("Relaunch", json!(false)),
                    ("MachineReceiver", json!(false)),
                    ("Registered", json!(true)),
                    ("Receiver", json!(0))
                ]
            ),
            0
        );
        assert_eq!(
            run(
                &["--machine-startup"],
                &[
                    ("Initialize", Value::Null),
                    ("Relaunch", json!(false)),
                    ("Acquire", json!(false))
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
        for retired in [
            "--resume-update",
            "--update-transaction",
            "--update-transaction=stale",
        ] {
            assert_eq!(plan(&["--startup", retired, "pending"])["route"], "Reject");
        }
    }

    #[test]
    fn cli_never_enters_a_window_or_retries_a_failed_request() {
        let scratch = tempfile::tempdir().unwrap();
        let config = scratch.path().join("missing.connection");
        let request = cli::Request {
            args: vec![
                "cli".into(),
                "upload".into(),
                "--connection".into(),
                config.display().to_string(),
            ],
            root: scratch.path().to_owned(),
            installed: true,
        };
        let invocations = std::cell::Cell::new(0);
        let code = run(
            request,
            &|request| {
                assert_eq!(request["action"], "Cli");
                invocations.set(invocations.get() + 1);
                Ok(Value::Bool(false))
            },
            &|| false,
            &|text| serde_json::from_str::<Value>(text).unwrap()["ok"] == false,
        );
        assert_eq!(code.unwrap(), 2);
        assert_eq!(invocations.get(), 1);
        let delegated = cli::Request {
            args: vec!["cli".into(), "connected".into(), "--worker".into()],
            root: scratch.path().to_owned(),
            installed: true,
        };
        assert_eq!(
            run(
                delegated,
                &|request| {
                    assert_eq!(request["action"], "Cli");
                    Ok(1.into())
                },
                &|| panic!("the owner already consumed the input"),
                &|_| panic!("the owner already wrote the reply"),
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn setup_routes_are_exact_and_never_open_a_workspace() {
        let bootstrap = |args: &[&str]| {
            let input = cli::Request {
                args: args.iter().map(|arg| arg.to_string()).collect(),
                root: std::env::temp_dir(),
                installed: false,
            };
            run(
                input,
                &|request| {
                    assert_eq!(
                        *request,
                        json!({"action":"Setup","plan":{"route":"Upgrade","pid":42}})
                    );
                    Ok(0.into())
                },
                &|| false,
                &|_| unreachable!(),
            )
            .unwrap()
        };
        assert_eq!(bootstrap(&["--installer-begin-upgrade", "42"]), 0);
        assert_eq!(bootstrap(&["--installer-begin-upgrade", "bad"]), 2);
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
            "Reject"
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
            "Reject"
        );
        assert_eq!(plan(&["--ui-job", "--unattended-agent"])["route"], "Reject");
        assert_eq!(plan(&["cli", "connected", "--worker"])["route"], "Cli");
        assert_eq!(
            plan(&["--unattended-agent", "--console-presence"])["route"],
            "NetworkWorker"
        );
        for args in [
            &["--unattended-agent"][..],
            &["--service-desktop", "--unattended-agent"],
            &["--unattended-agent", "--console-presence", "--startup"],
            &["--console-presence"],
            &["--windows-sharing", "scope", "on", "en"],
            &["--presence-tray", "pipe"],
            &["--share-desktop", "pipe"],
        ] {
            assert_eq!(plan(args)["route"], "Reject");
        }
    }

    #[test]
    fn startup_preserves_first_values_and_parent_identity() {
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
        ]);
        assert_eq!(p["language"], "fr");
        assert_eq!(p["dataRoot"], "");
        assert_eq!(p["waitPid"], 42);
        assert_eq!(p["waitTicks"], 638842200000000001_i64);
        assert_eq!(p["silent"], true);
        assert_eq!(p["startInTray"], false);
        assert_eq!(p["enableSupport"], true);
        assert_eq!(
            plan(&["--update-transaction", "next", "--resume-update"])["route"],
            "Reject"
        );
    }
}
