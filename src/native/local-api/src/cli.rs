use crate::{Command, machine_name, protocol::*, send};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, BufRead, Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

type Cancel = Arc<AtomicBool>;
const CLI_LIMIT: usize = 8 * 1024 * 1024;
const INVALID_REPLY: &str = "The client did not confirm the requested operation and target.";

fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let index = args.iter().position(|v| v == name)?;
    args.get(index + 1).map(String::as_str)
}

/// Validate explicit workspace flags identically at both ends of local IPC.
/// Normal application launches can specify a profile without loopback.
pub fn workspace_scope(args: &[String]) -> io::Result<(bool, Option<&Path>)> {
    let invalid =
        || malformed("An isolated workspace requires --loopback-only and one valid --data-root.");
    let mut loopback = false;
    let mut root = None;
    for (i, flag) in args.iter().enumerate() {
        match flag.as_str() {
            "--loopback-only" if !loopback => loopback = true,
            "--data-root" if root.is_none() => {
                let dir = args.get(i + 1).ok_or_else(invalid)?;
                if dir.trim().is_empty()
                    || dir.trim_start().starts_with('-')
                    || dir.chars().any(|c| c.is_control() || r#"<>|"?*"#.contains(c))
                    || Path::new(dir).components().any(|part| {
                        matches!(part, std::path::Component::Normal(s) if s.to_string_lossy().contains(':'))
                    })
                {
                    return Err(invalid());
                }
                root = Some(Path::new(dir));
            }
            other if other.starts_with("--") => {
                let key = other.to_ascii_lowercase();
                if key.starts_with("--loopback-only") || key.starts_with("--data-root") {
                    return Err(invalid());
                }
            }
            _ => {}
        }
    }
    if loopback && root.is_none() {
        return Err(invalid());
    }
    Ok((loopback, root))
}

// None must mean the caller selected the ordinary workspace. A malformed
// lab invocation must never probe, much less wake, the real desktop.
fn local_scope(args: &[String]) -> io::Result<Option<&Path>> {
    let (loopback, root) = workspace_scope(args)?;
    if !loopback && root.is_some() {
        return Err(malformed(
            "An isolated workspace requires --loopback-only and one valid --data-root.",
        ));
    }
    Ok(root)
}

fn read_request(args: &[String], cancel: &Cancel) -> io::Result<Value> {
    let path =
        option(args, "--request").ok_or_else(|| malformed("Expected --request FILE_OR_-."))?;
    let monitor = path == "-" && args.iter().any(|a| a == "--cancel-on-stdin-close");
    let mut bytes = Vec::new();
    let limit = (CLI_LIMIT + 1) as u64;
    if monitor {
        io::stdin()
            .lock()
            .take(limit)
            .read_until(b'\n', &mut bytes)?;
    } else if path == "-" {
        io::stdin().lock().take(limit).read_to_end(&mut bytes)?;
    } else {
        File::open(path)?.take(limit).read_to_end(&mut bytes)?;
    }
    if bytes.len() > CLI_LIMIT {
        return Err(malformed("Request exceeds 8 MiB."));
    }
    let mut request: Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
            .map_err(|_| malformed("Invalid request JSON."))?;
    if !request.is_object() {
        return Err(malformed(INVALID));
    }
    if request.get("id").is_none() {
        let id = identifier()?;
        request["id"] = format!(
            "{}-{}-{}-{}-{}",
            &id[..8],
            &id[8..12],
            &id[12..16],
            &id[16..20],
            &id[20..]
        )
        .into();
    }
    if request.get("timeoutSeconds").is_none() {
        request["timeoutSeconds"] = 60.into();
    }
    if monitor {
        // The MCP adapter keeps this pipe open until its single request ends.
        // A closed pipe cancels the outstanding operation, without retrying it.
        let cancel = cancel.clone();
        thread::Builder::new()
            .name("rd-stdin".into())
            .spawn(move || {
                let _ = io::stdin().read(&mut [0u8]);
                cancel.store(true, Ordering::Release);
            })?;
    }
    Ok(request)
}

fn execute(
    request: &Value,
    scope: Option<&Path>,
    cancel: Cancel,
    wake: impl FnOnce() -> bool,
    fallback: impl FnOnce(Value, Cancel) -> io::Result<Value>,
) -> io::Result<Value> {
    let id = request["id"]
        .as_str()
        .filter(|s| uuid(s))
        .ok_or_else(|| malformed("id must be a UUID."))?;
    let operation = request["operation"]
        .as_str()
        .ok_or_else(|| malformed(INVALID))?;
    let target = match request.get("targetId") {
        Some(value) => value.as_str().ok_or_else(|| malformed(INVALID))?,
        None => "",
    };
    let seconds = request["timeoutSeconds"]
        .as_u64()
        .filter(|n| (1..=300).contains(n))
        .ok_or_else(|| malformed("timeoutSeconds must be between 1 and 300."))?;
    let local = operation.starts_with("local.");
    if !local && scope.is_some() {
        return Err(malformed(
            "An isolated desktop cannot use the default connection.",
        ));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let reply = if local {
        let command = Command::from_request(request)?;
        send(&command, scope, || cancel.load(Ordering::Acquire), wake)?
    } else {
        // Non-local requests stay with the signed client's existing dispatch.
        // Never reinterpret them as desktop IPC, even on failure.
        let allowed = match operation {
            "reports" => target.is_empty(),
            "status" => target.is_empty() || remote_id(target),
            "system" | "processes" | "process.info" | "file.info" | "screenshot"
            | "android.touch" | "android.text" | "android.key" | "download" | "upload" => {
                remote_id(target)
            }
            _ => false,
        };
        if !allowed || request.get("args").is_some_and(|args| !args.is_object()) {
            return Err(malformed("Invalid connected-session target or operation."));
        }
        let (done, active) = mpsc::channel::<()>();
        let signal = cancel.clone();
        thread::Builder::new()
            .name("rd-deadline".into())
            .spawn(move || {
                if matches!(
                    active.recv_timeout(Duration::from_secs(seconds)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    signal.store(true, Ordering::Release);
                }
            })?;
        let result = fallback(request.clone(), cancel.clone());
        drop(done);
        result?
    };
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let actual = reply["targetId"].as_str().unwrap_or_default();
    let machine = reply["machine"].as_str().unwrap_or_default();
    let valid_target = if !target.is_empty() {
        actual == target
    } else if operation == "reports" {
        actual == "local-reports"
    } else if local {
        local_id(actual)
    } else {
        remote_id(actual)
    };
    if reply["id"] != id
        || !reply["ok"].is_boolean()
        || !valid_target
            && (!reply["targetId"].is_null()
                || !reply["data"].is_null()
                || !reply["machine"].is_null())
        || reply["ok"] == true
            && (!valid_target
                || reply["rpcOk"] != true
                || machine.trim().is_empty()
                || (local && machine != machine_name()?))
    {
        return Ok(failure(id, target, "invalid_reply", INVALID_REPLY));
    }
    Ok(reply)
}

fn error_reply(request: &Value, error: io::Error) -> Value {
    let code = match error.kind() {
        io::ErrorKind::PermissionDenied => "access_denied",
        io::ErrorKind::TimedOut | io::ErrorKind::Interrupted => "cancelled_or_timeout",
        io::ErrorKind::InvalidInput => "invalid_request",
        io::ErrorKind::InvalidData => "invalid_reply",
        _ => "transport_or_input",
    };
    failure(
        request["id"].as_str().unwrap_or(""),
        request["targetId"].as_str().unwrap_or(""),
        code,
        &error.to_string(),
    )
}

/// Run once in the CLI subprocess. The callback is invoked at most once and
/// only for a non-local operation. It must observe cancellation and enforce
/// the signed client's existing authorization, session and argument checks.
pub fn run_connected_with_fallback(
    args: &[String],
    wake: impl FnOnce() -> bool,
    fallback: impl FnOnce(Value, Arc<AtomicBool>) -> io::Result<Value>,
) -> i32 {
    let cancel = Arc::new(AtomicBool::new(false));
    let reply = match read_request(args, &cancel) {
        Ok(request) => local_scope(args)
            .and_then(|scope| execute(&request, scope, cancel, wake, fallback))
            .unwrap_or_else(|e| error_reply(&request, e)),
        Err(e) => error_reply(&Value::Null, e),
    };
    if writeln!(io::stdout().lock(), "{reply}").is_err() {
        return 2;
    }
    i32::from(reply["ok"] != true)
}

/// A persistent reader may inspect the local controller but cannot start or
/// end support, navigate, or dispatch a command to a connected device.
pub fn worker_local_read(request: &Value, cancel: Cancel) -> io::Result<Value> {
    if !matches!(
        request["operation"].as_str(),
        Some("local.status" | "local.devices")
    ) {
        return Err(malformed("Expected a local status or device list request."));
    }
    local_request(request, None, cancel, true)
}

/// Send one local command without interpreting any non-local operation as IPC.
pub fn local_request(
    request: &Value,
    scope: Option<&Path>,
    cancel: Cancel,
    interactive: bool,
) -> io::Result<Value> {
    if !request["operation"]
        .as_str()
        .is_some_and(|s| s.starts_with("local."))
    {
        return Err(malformed(INVALID));
    }
    execute(
        request,
        scope,
        cancel,
        || interactive && crate::wake_self(),
        |_, _| Err(malformed(INVALID)),
    )
}

pub fn run_connected(args: &[String], wake: impl FnOnce() -> bool) -> i32 {
    run_connected_with_fallback(args, wake, |request, _| {
        Ok(failure(
            request["id"].as_str().unwrap_or(""),
            request["targetId"].as_str().unwrap_or(""),
            "not_connected",
            "An authenticated support session is required.",
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worker_reads_reject_actions_and_preserve_cancellation() {
        let cancelled = Arc::new(AtomicBool::new(true));
        for operation in [
            "local.status",
            "local.devices",
            "local.connect",
            "local.end_support",
            "status",
        ] {
            let request =
                json!({"operation":operation,"id":identifier().unwrap(),"timeoutSeconds":5});
            let error = worker_local_read(&request, cancelled.clone()).unwrap_err();
            assert_eq!(
                error.kind() == io::ErrorKind::Interrupted,
                matches!(operation, "local.status" | "local.devices")
            );
        }
    }

    #[test]
    fn invalid_scopes_never_select_the_default_workspace() {
        let isolated = "--loopback-only";
        let root = "--data-root";
        let dir = r"C:\Fixture Root";
        for flags in [
            vec![isolated],
            vec![isolated, root],
            vec![isolated, root, "  "],
            vec![isolated, root, "--request", "-"],
            vec![isolated, root, r"C:\bad*name"],
            vec![isolated, root, dir, root, dir],
            vec![isolated, isolated, root, dir],
            vec![root, dir],
            vec!["--data-root=other"],
        ] {
            let args = flags.iter().copied().map(String::from).collect::<Vec<_>>();
            assert!(local_scope(&args).is_err(), "{flags:?}");
        }
        assert_eq!(local_scope(&[]).unwrap(), None);
        let args = [isolated, root, dir].map(String::from);
        let scope = local_scope(&args).unwrap();
        assert_eq!(scope, Some(Path::new(dir)));
        let request = json!({"operation":"status","id":identifier().unwrap(),"timeoutSeconds":5});
        assert!(
            execute(
                &request,
                scope,
                Cancel::default(),
                || panic!(),
                |_, _| panic!()
            )
            .is_err()
        );
    }

    #[test]
    fn signed_dispatch_requires_the_requested_target_and_request_id() {
        let target = format!("{}.{}", "A".repeat(64), "B".repeat(64));
        let request = json!({"operation":"system","id":identifier().unwrap(),
            "targetId":target,"args":{},"timeoutSeconds":5});
        let valid = json!({"id":request["id"], "targetId":target, "ok":true, "rpcOk":true,
            "machine":"fixture", "data":{"version":"1"}});
        for (field, replacement) in [
            ("id", json!("other")),
            ("targetId", json!("untrusted")),
            ("rpcOk", json!(false)),
            ("machine", json!("")),
        ] {
            let mut forged = valid.clone();
            forged[field] = replacement;
            let reply = execute(
                &request,
                None,
                Cancel::default(),
                || panic!(),
                |r, _| {
                    assert_eq!(r, request);
                    Ok(forged)
                },
            )
            .unwrap();
            assert_eq!(reply["error"], "invalid_reply");
            assert_eq!(reply["id"], request["id"]);
            assert!(reply["data"].is_null());
        }
        let reply = execute(
            &request,
            None,
            Cancel::default(),
            || panic!(),
            |_, _| Ok(valid.clone()),
        )
        .unwrap();
        assert_eq!(reply, valid);
        let mut stale = valid;
        stale["ok"] = false.into();
        stale["targetId"] = "other".into();
        let rejected = execute(
            &request,
            None,
            Cancel::default(),
            || panic!(),
            |_, _| Ok(stale),
        )
        .unwrap();
        assert_eq!(rejected["error"], "invalid_reply");
        assert!(rejected["data"].is_null() && rejected["machine"].is_null());
        for field in ["targetId", "machine"] {
            let mut failed = failure(
                request["id"].as_str().unwrap(),
                "",
                "unavailable",
                "offline",
            );
            failed[field] = json!({"unexpected":true});
            let reply = execute(
                &request,
                None,
                Cancel::default(),
                || panic!(),
                |_, _| Ok(failed),
            )
            .unwrap();
            assert_eq!(reply["error"], "invalid_reply");
        }
        let mut excluded = request.clone();
        excluded["operation"] = "command".into();
        assert!(
            execute(
                &excluded,
                None,
                Cancel::default(),
                || panic!(),
                |_, _| panic!()
            )
            .is_err()
        );
        let cancelled = Arc::new(AtomicBool::new(true));
        assert!(execute(&request, None, cancelled, || panic!(), |_, _| panic!()).is_err());
    }

    #[test]
    fn device_and_session_actions_are_strictly_scoped() {
        let status = json!({"id":identifier().unwrap(), "operation":"local.status","args":{},
            "timeoutSeconds":60});
        assert!(Command::from_request(&status).is_ok());
        let mut call = status;
        call["targetId"] = format!("local-{}", identifier().unwrap()).into();
        assert!(Command::from_request(&call).is_err());
        call["operation"] = "local.connect".into();
        call["args"] = json!({"deviceId":"a".repeat(64)});
        assert!(Command::from_request(&call).is_err());
        call["args"] = json!({"deviceId":"A".repeat(64)});
        assert!(Command::from_request(&call).is_ok());
        call["operation"] = "local.end_support".into();
        call["args"] = json!({"role":"controller"});
        assert!(Command::from_request(&call).is_err());
        call["args"]["sessionId"] = "D".repeat(64).into();
        assert!(Command::from_request(&call).is_ok());
        call["args"]["role"] = "other".into();
        assert!(Command::from_request(&call).is_err());
    }
}
