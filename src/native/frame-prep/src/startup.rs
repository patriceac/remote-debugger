//! Parse the installed Windows command line before the host initializes a UI,
//! opens a profile or consumes CLI input. Worker arguments stay with the caller.
use serde_json::{Value, json};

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
        ["--sync-support-preference"] => "SyncPreference",
        _ if prefixed("--sync-support-preference") => "Reject",
        [] | ["--controller"] => return client("Workspace", args),
        ["--startup"] => return client("Startup", args),
        ["--user-software", _] => "UserSoftware",
        ["--windows-sharing", _, _, _] => "WindowsSharing",
        ["--presence-tray", _] => "PresenceTray",
        ["--share-desktop", _] => "ShareDesktop",
        _ if args.contains(&"--unattended-agent") => "UnattendedAgent",
        ["--elevated-job", _] => "ElevatedJob",
        ["--ui-job", _] => "UiJob",
        ["cli", ..] => "Cli",
        _ => return client("RunClient", args),
    };
    json!({"route":route})
}

/// # Safety
/// The caller lends a readable UTF-8 JSON string array and a writable buffer
/// of `capacity` bytes. No addresses are retained after this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_startup_plan(
    input: *const u8,
    len: usize,
    output: *mut u8,
    capacity: usize,
) -> i32 {
    if input.is_null() || output.is_null() || !(1..=512 * 1024).contains(&len) {
        return -1;
    }
    let bytes = unsafe { std::slice::from_raw_parts(input, len) };
    let Ok(args) = serde_json::from_slice::<Vec<String>>(bytes) else {
        return -1;
    };
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let reply = plan(&args).to_string();
    if reply.len() > capacity {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(reply.as_ptr(), output, reply.len()) };
    reply.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_workspace_and_worker_routes_keep_their_precedence() {
        assert_eq!(plan(&[])["route"], "Workspace");
        assert_eq!(plan(&["--controller"])["route"], "Workspace");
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
