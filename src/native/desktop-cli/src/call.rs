//! Read-only Windows diagnostics on a borrowed native viewer lease. The
//! general-purpose managed CLI never sees a request or result from this path.
use rd_controller::Controller;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};

const LIMIT: u64 = 8 * 1024 * 1024;
static CANCELLED: AtomicBool = AtomicBool::new(false);
type Reply = (Value, i32);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    operation: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    args: Arguments,
    timeout_seconds: Option<i32>,
    #[serde(default)]
    target_id: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    pid: Option<u32>,
}

#[derive(Debug, PartialEq)]
enum Query {
    Status,
    Monitors,
    System,
    Processes,
    ProcessInfo(u32),
}

fn read(input: impl Read) -> io::Result<Request> {
    let mut bytes = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Request exceeds 8 MiB.",
        ));
    }
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid diagnostic call request.",
        )
    })
}

fn reply(id: &str, data: Value, error: Option<&str>, message: Option<&str>) -> Reply {
    (
        json!({"id":id,"ok":error.is_none(),"data":data,"error":error,"message":message,"keepAlive":false}),
        i32::from(error.is_some()),
    )
}

fn execute(
    request: Request,
    expected: &str,
    fetch: impl FnOnce(Query, &str, Duration) -> io::Result<Value>,
) -> io::Result<Reply> {
    let id = match request.id {
        Some(id) => id,
        None => crate::request_id()?,
    };
    let failure =
        |code: &str, message: &str| Ok(reply(&id, Value::Null, Some(code), Some(message)));
    if !rd_local_api::uuid(&id) {
        return failure("invalid_id", "Request id must be a UUID.");
    }
    let target = &request.target_id;
    if !target.is_empty()
        && (!rd_local_api::remote_id(target)
            || !target.split_once('.').is_some_and(|(id, _)| id == expected))
    {
        return failure(
            "target_changed",
            "The selected device changed. Call remote_status again.",
        );
    }
    // The ordinary call CLI clamps the timeout. The connected interface
    // has its own strict validation and keeps rejecting out-of-range values.
    let seconds = request.timeout_seconds.unwrap_or(60).clamp(1, 300) as u64;
    let query = match (request.operation.as_str(), request.args.pid) {
        ("status", None) => Query::Status,
        ("monitors", None) => Query::Monitors,
        ("system", None) => Query::System,
        ("processes", None) => Query::Processes,
        ("process.info", Some(pid)) if (1..=i32::MAX as u32).contains(&pid) => {
            Query::ProcessInfo(pid)
        }
        ("status" | "monitors" | "system" | "processes" | "process.info", _) => {
            return failure("invalid_request", "Invalid diagnostic arguments.");
        }
        _ => {
            return failure(
                "unsupported",
                "This operation is unavailable on the native trial session.",
            );
        }
    };
    match fetch(query, target, Duration::from_secs(seconds)) {
        Ok(data) => Ok(reply(&id, data, None, None)),
        Err(e) => match rd_controller::remote_error_code(&e) {
            Some(code) => failure(code, &e.to_string()),
            None if e.kind() == io::ErrorKind::Interrupted
                && !CANCELLED.load(Ordering::Acquire) =>
            {
                failure(
                    "target_changed",
                    "The support session changed. Call remote_status again.",
                )
            }
            None if e.kind() == io::ErrorKind::Unsupported => {
                failure("unsupported", &e.to_string())
            }
            None if e.kind() == io::ErrorKind::TimedOut => {
                Err(io::Error::new(io::ErrorKind::Interrupted, e))
            }
            None => Err(e),
        },
    }
}

fn dispatch(
    root: &Path,
    path: &str,
    expected: &str,
    stdin: impl FnOnce() -> io::Result<Request>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Reply> {
    let request = if path == "-" {
        stdin()?
    } else {
        if path.starts_with(['\\', '/']) && path[1..].starts_with(['\\', '/']) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        read(file)?
    };
    let check = || -> io::Result<()> {
        if cancelled() || Controller::native_connection_id(root)?.as_deref() != Some(expected) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    };
    execute(request, expected, |query, target, budget| {
        check()?;
        let owner = Controller::open(root)?;
        check()?;
        let session = owner.attach_native_diagnostic(expected, target, budget)?;
        if session.is_android() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This operation is available only on Windows.",
            ));
        }
        let generation = session.target_id()?;
        check()?;
        // These Session methods recheck the grant and use the generation
        // validated by the authenticated heartbeat when sending each RPC.
        let result = match query {
            Query::Status => session.status(),
            Query::Monitors => session.monitors(),
            Query::System => session.system(),
            Query::Processes => session.processes(),
            Query::ProcessInfo(pid) => session.process_info(pid),
        };
        check()?;
        if session.target_id()? != generation {
            return Err(io::ErrorKind::Interrupted.into());
        }
        result
    })
}

/// A library host owns its input, Ctrl+C and module lifetime. Pin the grant
/// before touching stdin. Never install a second handler or detach a reader.
pub fn diagnostic(
    root: &Path,
    path: &str,
    stdin: impl FnOnce() -> io::Result<String>,
    cancelled: &dyn Fn() -> bool,
) -> Option<(i32, String)> {
    let result = match Controller::native_connection_id(root) {
        Ok(None) => return None,
        Ok(Some(id)) => dispatch(root, path, &id, || read(stdin()?.as_bytes()), cancelled),
        Err(error) => Err(error),
    };
    Some(crate::output(result))
}

fn standalone(root: &Path, path: &str, expected: &str) -> io::Result<Reply> {
    dispatch(root, path, expected, || read(io::stdin().lock()), &|| {
        CANCELLED.load(Ordering::Acquire)
    })
}

unsafe extern "system" fn interrupt(event: u32) -> i32 {
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        CANCELLED.store(true, Ordering::Release);
        return 1;
    }
    0
}

pub(super) fn run(root: &Path, path: &str, expected: &str) -> io::Result<Reply> {
    // This is a one-shot subprocess. Ctrl+C must also cancel a blocked stdin
    // read or socket, without closing the viewer's session or replaying a call.
    // SAFETY: the handler accesses only a process-lifetime atomic flag.
    if unsafe { SetConsoleCtrlHandler(Some(interrupt), 1) } == 0 {
        return standalone(root, path, expected);
    }
    let (root, path, expected) = (root.to_owned(), path.to_owned(), expected.to_owned());
    let result = (|| {
        let worker = thread::Builder::new()
            .name("rd-diagnostic".into())
            .spawn(move || standalone(&root, &path, &expected))?;
        while !worker.is_finished() && !CANCELLED.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(20));
        }
        if CANCELLED.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        worker
            .join()
            .map_err(|_| io::Error::other("Diagnostic worker stopped."))?
    })();
    // SAFETY: unregister the same static callback before the CLI returns.
    unsafe {
        SetConsoleCtrlHandler(Some(interrupt), 0);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "5be6d265-407f-4ecf-8652-15db90ae5ca1";

    #[test]
    fn borrowed_diagnostic_calls_preserve_the_request_and_reply_contract() {
        let expected = "C".repeat(64);
        let target = format!("{expected}.{}", "D".repeat(64));
        for (operation, query) in [
            ("status", Query::Status),
            ("monitors", Query::Monitors),
            ("system", Query::System),
            ("processes", Query::Processes),
            ("process.info", Query::ProcessInfo(5)),
        ] {
            let args = if operation == "process.info" {
                json!({"pid":5})
            } else {
                json!({})
            };
            let json = json!({"id":ID,"operation":operation,"targetId":target,"args":args,"timeoutSeconds":8});
            let request = read(format!("\u{feff}{json}\r\n").as_bytes()).unwrap();
            let (response, exit) = execute(request, &expected, |op, actual, budget| {
                assert_eq!(
                    (op, actual, budget),
                    (query, target.as_str(), Duration::from_secs(8))
                );
                Ok(json!({"value":42}))
            })
            .unwrap();
            assert_eq!(exit, 0);
            assert_eq!(
                response,
                json!({"id":ID,"ok":true,"data":{"value":42},"error":null,"message":null,"keepAlive":false})
            );
        }
    }

    #[test]
    fn invalid_or_out_of_scope_calls_never_reach_the_viewer() {
        for text in [
            r#"{"operation":"command"}"#,
            r#"{"operation":"local.connect"}"#,
            r#"{"operation":"screenshot"}"#,
            r#"{"operation":"status","targetId":"other"}"#,
            r#"{"operation":"monitors","args":{"pid":5}}"#,
            r#"{"operation":"process.info","args":{"pid":2147483648}}"#,
            r#"{"operation":"processes","id":"invalid"}"#,
        ] {
            let (response, exit) =
                execute(read(text.as_bytes()).unwrap(), "", |_, _, _| unreachable!()).unwrap();
            assert_eq!(exit, 1);
            assert!(response["data"].is_null());
        }
        assert!(
            read(br#"{"operation":"status","args":{"file":"UNEXPECTED"}}"#.as_slice()).is_err()
        );
        let status = || read(br#"{"operation":"status"}"#.as_slice()).unwrap();
        let mut timed = status();
        timed.timeout_seconds = Some(0);
        let (exit, body) = crate::output(execute(timed, "", |_, _, budget| {
            assert_eq!(budget, Duration::from_secs(1));
            Err(io::ErrorKind::TimedOut.into())
        }));
        assert_eq!(exit, 2);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"],
            "cancelled"
        );
        let (reply, code) = execute(status(), "", |_, _, _| {
            Err(io::ErrorKind::Interrupted.into())
        })
        .unwrap();
        assert_eq!(code, 1);
        assert_eq!(reply["error"], "target_changed");
        let (code, _) = crate::output(execute(status(), "", |_, _, _| {
            Err(io::ErrorKind::PermissionDenied.into())
        }));
        assert_eq!(code, 2);
    }
}
