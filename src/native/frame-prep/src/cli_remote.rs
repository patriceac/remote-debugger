//! The CLI owns its protected grant, request validation, cancellation and output.
use rd_controller::SavedClient;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

type Output = io::Result<(i32, String)>;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn output(reply: Value) -> Output {
    Ok((i32::from(reply["ok"] != true), format!("{reply}\r\n")))
}

fn needs_upgrade(state: &Value) -> io::Result<bool> {
    if state["compatible"] == true {
        return Ok(false);
    }
    if state["android"] == true {
        return Err(io::Error::other(
            "The Android support session is not ready.",
        ));
    }
    if state["legacy"] != true {
        return Err(io::Error::other(
            "The Windows support session is not ready.",
        ));
    }
    Ok(true)
}

fn needs_session(operation: &str) -> bool {
    !matches!(
        operation,
        "status"
            | "maintenance.status"
            | "session.heartbeat"
            | "session.end"
            | "revoke"
            | "session.disconnect"
            | "cancel"
            | "update.cancel"
            | "update.resume"
            | "update.status"
    )
}

fn call(
    request: &Value,
    ready: impl FnOnce(&str) -> io::Result<()>,
    send: impl Fn(&str, Value, &str, i32) -> io::Result<Value>,
    cancelled: &dyn Fn() -> bool,
) -> Output {
    let op = match &request["operation"] {
        Value::String(value) if !value.trim().is_empty() => value.as_str(),
        _ => return Err(invalid("Expected an operation name.")),
    };
    if matches!(op, "pair" | "screen.stream") {
        return Err(invalid("Use the dedicated pair or stream CLI verb."));
    }
    let id = match &request["id"] {
        Value::Null => rd_desktop_cli::request_id()?,
        Value::String(value) => value.clone(),
        _ => return Err(invalid("Expected a request id.")),
    };
    let seconds = match request.get("timeoutSeconds") {
        None => 60,
        Some(n) => n
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| invalid("Invalid timeoutSeconds."))?,
    };
    if needs_session(op)
        && let Err(error) = ready(op)
    {
        if error.kind() == io::ErrorKind::Unsupported {
            return output(json!({"ok":false,"id":id,"data":null,
                "error":"unsupported","message":error.to_string()}));
        }
        return Err(error);
    }
    let args = request.get("args").cloned().unwrap_or_else(|| json!({}));
    let result = send(op, args, &id, seconds);
    if let Err(e) = &result
        && e.kind() == io::ErrorKind::Interrupted
        && cancelled()
        && let Ok(cancel_id) = rd_desktop_cli::request_id()
    {
        let _ = send("cancel", json!({"id":id}), &cancel_id, 5);
    }
    output(result?)
}

// Read redirected workers on the host thread. Peek only the borrowed input
// pipe so a completed reply can be emitted even when the next line is partial.
struct Input {
    pipe: Option<std::fs::File>,
    buffered: Vec<u8>,
}
impl Input {
    fn open() -> io::Result<Self> {
        use std::os::windows::io::{AsHandle, AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
        let stdin = io::stdin();
        let pipe = if unsafe { GetFileType(stdin.as_raw_handle()) } == FILE_TYPE_PIPE {
            Some(std::fs::File::from(stdin.as_handle().try_clone_to_owned()?))
        } else {
            None
        };
        Ok(Self {
            pipe,
            buffered: Vec::new(),
        })
    }
    fn available(&self) -> io::Result<Option<u32>> {
        use std::{os::windows::io::AsRawHandle, ptr::null_mut};
        use windows_sys::Win32::{
            Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED},
            System::Pipes::PeekNamedPipe,
        };
        let Some(pipe) = &self.pipe else {
            return Ok(Some(0));
        };
        let mut bytes = 0;
        if unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut bytes,
                null_mut(),
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            if matches!(
                error.raw_os_error().map(|n| n as u32),
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
            ) {
                return Ok(None);
            }
            return Err(error);
        }
        Ok(Some(bytes))
    }
    fn read(
        &mut self,
        line: bool,
        limit: usize,
        mut idle: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Option<String>> {
        use std::io::{BufRead, Read};
        if self.pipe.is_none() {
            idle()?;
            let mut reader = io::stdin().lock().take((limit + 1) as u64);
            if line {
                reader.read_until(b'\n', &mut self.buffered)?;
            } else {
                reader.read_to_end(&mut self.buffered)?;
            }
        }
        let mut checked = 0;
        loop {
            let delimiter = if line {
                self.buffered[checked..]
                    .iter()
                    .position(|b| *b == b'\n')
                    .map(|i| i + checked + 1)
            } else {
                None
            };
            if delimiter.unwrap_or(self.buffered.len()) > limit {
                return Err(invalid("CLI request exceeds the input limit."));
            }
            if let Some(end) = delimiter {
                let remainder = self.buffered.split_off(end);
                return decode(std::mem::replace(&mut self.buffered, remainder)).map(Some);
            }
            if self.pipe.is_none() {
                break;
            }
            checked = self.buffered.len();
            idle()?;
            match self.available()? {
                None => break,
                Some(0) => std::thread::sleep(Duration::from_millis(12)),
                Some(available) => {
                    let mut buf = [0; 8192];
                    let count = buf.len().min(available as usize);
                    let n = self.pipe.as_mut().unwrap().read(&mut buf[..count])?;
                    if n == 0 {
                        break;
                    }
                    self.buffered.extend_from_slice(&buf[..n]);
                }
            }
        }
        if self.buffered.is_empty() {
            Ok(None)
        } else {
            decode(std::mem::take(&mut self.buffered)).map(Some)
        }
    }
}

pub(super) fn read_pairing_code(
    cancelled: &dyn Fn() -> bool,
) -> io::Result<zeroize::Zeroizing<String>> {
    let line = Input::open()?
        .read(true, 128, || check(cancelled))?
        .unwrap_or_default();
    Ok(zeroize::Zeroizing::new(line))
}

fn decode(bytes: Vec<u8>) -> io::Result<String> {
    if let Some(data) = bytes
        .strip_prefix(&[0xff, 0xfe])
        .or_else(|| bytes.strip_prefix(&[0xfe, 0xff]))
    {
        let little = bytes[0] == 0xff;
        let (words, rest) = data.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(invalid("Incomplete UTF-16 input."));
        }
        let iter = words.iter().copied().map(|pair| {
            if little {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        });
        return char::decode_utf16(iter)
            .collect::<Result<_, _>>()
            .map_err(|_| invalid("Invalid UTF-16 input."));
    }
    let text = String::from_utf8(bytes).map_err(|_| invalid("Invalid UTF-8 input."))?;
    Ok(text
        .strip_prefix('\u{feff}')
        .map(str::to_owned)
        .unwrap_or(text))
}

fn check(cancelled: &dyn Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

// Only the entry thread polls the host. Join every blocking operation before returning.
fn monitored<T: Send>(
    mut interrupted: impl FnMut() -> io::Result<bool>,
    work: impl FnOnce(Arc<AtomicBool>) -> io::Result<T> + Send,
) -> io::Result<T> {
    let flag = Arc::new(AtomicBool::new(interrupted()?));
    std::thread::scope(|scope| {
        let signal = flag.clone();
        let handle = std::thread::Builder::new().spawn_scoped(scope, move || work(signal))?;
        let mut poll_error = None;
        while !handle.is_finished() {
            match interrupted() {
                Ok(false) => std::thread::sleep(Duration::from_millis(12)),
                stop => {
                    flag.store(true, Ordering::Release);
                    poll_error = stop.err();
                    break;
                }
            }
        }
        let result = handle
            .join()
            .map_err(|_| io::Error::other("Client operation stopped."))?;
        match poll_error {
            Some(e) => Err(e),
            None => result,
        }
    })
}

fn unscoped(job: &Value) -> bool {
    job["root"].is_null() && job["connection"].is_null() && job["loopback"] != true
}

pub(super) fn run(
    job: &Value,
    cancelled: &dyn Fn() -> bool,
    root: &Path,
    interactive: bool,
) -> Output {
    let op = job["operation"]
        .as_str()
        .ok_or_else(|| invalid("Missing CLI operation."))?;
    let config = match job["connection"].as_str() {
        Some(path) => std::path::absolute(path)?,
        None => root.join("controller.connection"),
    };
    let scope = rd_desktop_cli::SavedScope {
        config: &config,
        root: job["root"].as_str().map(Path::new),
        default_root: root,
        loopback: job["loopback"] == true,
        interactive,
        worker: op == "Worker",
    };
    if op == "Worker" {
        let mut input = Input::open()?;
        let next = || {
            input
                .read(true, rd_desktop_cli::WORKER_LINE_BYTES, || check(cancelled))?
                .as_deref()
                .map(rd_desktop_cli::parse_worker_line)
                .transpose()
        };
        let status = if unscoped(job) && rd_controller::Controller::native_grant(root)? {
            rd_desktop_cli::run_worker_with(root, next)
        } else {
            rd_desktop_cli::run_worker_dispatch(next, |request, cancel| {
                scope.dispatch(request, cancel)
            })
        };
        return Ok((status, String::new()));
    }
    let path = job["request"].as_str().unwrap_or_default();
    if op == "Call" && job["nativeCall"] == true && unscoped(job) {
        let stdin = || {
            Input::open()?
                .read(false, 8 * 1024 * 1024, || check(cancelled))?
                .ok_or_else(|| invalid("Missing CLI request."))
        };
        if let Some(response) = rd_desktop_cli::diagnostic(root, path, stdin, cancelled) {
            return Ok(response);
        }
    }
    let read = || -> io::Result<(Value, Option<Input>)> {
        let monitor = op == "Connected" && job["monitorInput"] == true;
        let (text, input) = if path == "-" {
            let mut reader = Input::open()?;
            let text = reader
                .read(monitor, 8 * 1024 * 1024, || check(cancelled))?
                .ok_or_else(|| invalid("Missing CLI request."))?;
            (text, monitor.then_some(reader))
        } else {
            (decode(std::fs::read(path)?)?, None)
        };
        check(cancelled)?;
        let request: Value =
            serde_json::from_str(&text).map_err(|_| invalid("Invalid request JSON."))?;
        if !request.is_object() {
            return Err(invalid("Expected a request object."));
        }
        Ok((request, input))
    };
    if op == "Connected" {
        let (mut request, input) = read()?;
        if request.get("id").is_none() {
            request["id"] = rd_desktop_cli::request_id()?.into();
        }
        if request.get("timeoutSeconds").is_none() {
            request["timeoutSeconds"] = 60.into();
        }
        let operation = request["operation"].as_str().unwrap_or_default();
        let viewer = unscoped(job)
            && !operation.starts_with("local.")
            && operation != "reports"
            && rd_controller::Controller::native_grant(root)?;
        let interrupted = || {
            Ok(cancelled()
                || match &input {
                    Some(source) => source.available()?.is_none(),
                    None => false,
                })
        };
        return output(monitored(interrupted, |cancel| {
            if viewer {
                rd_desktop_cli::connected(&request, root, &cancel).unwrap_or_else(|| {
                    Ok(json!({"id":request["id"],"targetId":request["targetId"],"ok":false,
                        "error":"unsupported","message":"This operation is unavailable on a borrowed viewer session."}))
                })
            } else {
                Ok(scope.dispatch(&request, cancel))
            }
        })?);
    }

    // Recheck the selected grant after reading redirected input and use the
    // same pinned session for all operations in this synchronization.
    let client = Arc::new(SavedClient::load(&config, None)?);
    let interrupted = || Ok(cancelled());
    let sync = || {
        let current = SavedClient::load(&config, None)?;
        if current.connection_id() != client.connection_id() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The selected device changed. Reconnect before synchronizing.",
            ));
        }
        monitored(interrupted, |cancel| synchronize(&current, &cancel))
    };
    let ready = |operation: &str, args: &Value| {
        let state = monitored(interrupted, |cancel| {
            client.heartbeat(operation, args, &cancel)
        })?;
        if needs_upgrade(&state)? {
            sync()?;
        }
        Ok(())
    };
    if op == "Call" {
        let (request, _) = read()?;
        return call(
            &request,
            |operation| ready(operation, &request["args"]),
            |operation, args, id, seconds| {
                if operation == "cancel" && cancelled() {
                    return client.call(operation, args, id, seconds, &AtomicBool::new(false));
                }
                monitored(interrupted, |cancel| {
                    client.call(operation, args, id, seconds, &cancel)
                })
            },
            cancelled,
        );
    }
    if op == "Sync" {
        return output(json!({"ok":true,"synchronization":sync()?}));
    }
    ready(
        match op {
            "Upload" => "upload",
            "Download" => "download",
            _ => op,
        },
        &Value::Null,
    )?;
    let monitor = job["monitor"].as_i64().unwrap_or_default() as i32;
    let file = job["file"].as_str().unwrap_or_default();
    let remote = job["path"].as_str().unwrap_or_default();
    match op {
        "Stream" => {
            let report = monitored(interrupted, |cancel| {
                let mut frames = client.frames(
                    job["fps"].as_u64().unwrap_or_default() as u32,
                    monitor,
                    job["seconds"].as_u64().unwrap_or_default() as u32,
                )?;
                crate::cli_stream::collect(job, || frames.next_frame(&cancel), &|| {
                    cancel.load(Ordering::Acquire)
                })
            })?
            .to_string();
            if let Some(path) = job["report"].as_str().filter(|s| !s.is_empty()) {
                check(cancelled)?;
                std::fs::write(path, &report)?;
            }
            Ok((0, format!("{report}\r\n")))
        }
        "Screenshot" => {
            let start = Instant::now();
            let frame = monitored(interrupted, |cancel| client.screenshot(monitor, &cancel))?;
            check(cancelled)?;
            output(rd_desktop_cli::save_screenshot(&frame, file, start)?)
        }
        "Upload" => {
            let data = monitored(interrupted, |cancel| {
                client.upload(Path::new(file), remote, &cancel, root)
            })?;
            output(json!({"ok":true,"data":data}))
        }
        "Download" => {
            monitored(interrupted, |cancel| {
                client.download(remote, Path::new(file), &cancel)
            })?;
            output(json!({"ok":true,"file":file}))
        }
        _ => Err(invalid("Unknown remote operation.")),
    }
}

fn synchronize(client: &SavedClient, cancelled: &AtomicBool) -> io::Result<Value> {
    let controller = crate::cli_platform::running_image()?;
    let snapshot = client.invoke("update.snapshot", json!({}), 30, cancelled)?;
    let agent = &snapshot["agent"];
    exact_match(&controller, agent)?;
    client.invoke(
        "update.confirm",
        json!({"sha256":controller["sha256"]}),
        30,
        cancelled,
    )?;
    client.invoke("platform.ensureCurrent", json!({}), 240, cancelled)?;
    Ok(
        json!({"alreadyMatched":true,"updated":false,"controller":controller,"agent":agent,
        "plannedDisconnectDeadlineUtc":null,
        "message":"Agent executable is current and protected support was verified on the same release."}),
    )
}

fn exact_match(controller: &Value, agent: &Value) -> io::Result<()> {
    for snapshot in [controller, agent] {
        if !snapshot["path"]
            .as_str()
            .is_some_and(|p| Path::new(p).is_absolute())
            || !matches!(snapshot["size"].as_u64(), Some(1..=1_073_741_824))
            || !["sha256", "signerThumbprint"].iter().all(|field| {
                snapshot[field]
                    .as_str()
                    .is_some_and(|v| rd_update_job::digest_id(&v.to_ascii_uppercase()))
            })
        {
            return Err(invalid("Invalid executable snapshot."));
        }
    }
    // Never enter a transfer or commit path in a private Windows trial.
    if controller["size"] != agent["size"]
        || !["sha256", "signerThumbprint"].iter().all(|field| {
            controller[field]
                .as_str()
                .unwrap_or_default()
                .eq_ignore_ascii_case(agent[field].as_str().unwrap_or_default())
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This local trial cannot update other PCs. Both PCs need the same published version.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_confirms_only_the_same_signed_bytes() {
        let local = json!({"path":r"C:\Test\RemoteDebugger.exe", "size":17,
            "sha256":"A3".repeat(32),"signerThumbprint":"FC".repeat(32)});
        let mut remote = local.clone();
        remote["path"] = json!(r"D:\Support\RemoteDebugger.Support.exe");
        remote["sha256"] = json!("a3".repeat(32));
        assert!(exact_match(&local, &remote).is_ok());
        for (field, invalid) in [
            ("size", json!(-1)),
            ("size", json!(16)),
            ("path", json!("relative.exe")),
            ("sha256", json!("FF".repeat(32))),
            ("signerThumbprint", Value::Null),
        ] {
            let mut changed = remote.clone();
            changed[field] = invalid;
            assert!(exact_match(&local, &changed).is_err());
        }
    }
    use std::cell::RefCell;

    #[test]
    fn only_a_legacy_windows_heartbeat_can_trigger_sync_before_transfer() {
        assert!(!needs_upgrade(&json!({"compatible":true})).unwrap());
        assert!(needs_upgrade(&json!({"android":true,"legacy":true})).is_err());
        assert!(needs_upgrade(&json!({"legacy":true})).unwrap());
        assert!(needs_upgrade(&json!({"compatible":false})).is_err());
        let (exit, body) = call(
            &json!({"id":"fixture","operation":"command"}),
            |op| {
                rd_controller::ToolAvailability::from_heartbeat(&json!({"userCommands":false}))
                    .require(op)
            },
            |_, _, _, _| panic!("A denied tool must not be sent"),
            &|| false,
        )
        .unwrap();
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(exit, 1);
        assert_eq!(reply["id"], "fixture");
        assert_eq!(reply["error"], "unsupported");
    }

    #[test]
    fn only_ordinary_profile_commands_can_borrow_a_viewer() {
        assert!(unscoped(&json!({})));
        for scoped in [
            json!({"loopback":true}),
            json!({"root":"other"}),
            json!({"connection":"file"}),
        ] {
            assert!(!unscoped(&scoped))
        }
        assert_eq!(decode(vec![0xff, 0xfe, b'{', 0, b'}', 0]).unwrap(), "{}");
        assert!(decode(vec![0xff, 0xfe, 1]).is_err());
    }

    #[test]
    fn forwarded_args_preserve_large_and_fractional_numbers() {
        let request: Value = serde_json::from_str(
            r#"{"operation":"status","args":[1234567890123456789012,0.1234567890123456789]}"#,
        )
        .unwrap();
        call(
            &request,
            |_| panic!(),
            |_, args, _, _| {
                assert_eq!(
                    args.to_string(),
                    "[1234567890123456789012,0.1234567890123456789]"
                );
                Ok(json!({"ok":true}))
            },
            &|| false,
        )
        .unwrap();
    }

    #[test]
    fn cancelled_call_preserves_request_id_and_never_retries() {
        let actions = RefCell::new(Vec::new());
        let result = call(
            &json!({"id":"abc","operation":"status"}),
            |_| panic!(),
            |op, args, id, _| {
                actions.borrow_mut().push(op.to_owned());
                if op == "cancel" {
                    assert_eq!(args["id"], "abc");
                    assert_ne!(id, "abc");
                } else {
                    assert_eq!(id, "abc");
                }
                Err(io::ErrorKind::Interrupted.into())
            },
            &|| true,
        );
        assert!(result.is_err());
        assert_eq!(actions.take(), ["status", "cancel"]);
        for op in ["pair", "screen.stream", "", "  "] {
            assert!(
                call(
                    &json!({"operation":op}),
                    |_| panic!(),
                    |_, _, _, _| panic!(),
                    &|| false
                )
                .is_err()
            );
        }
    }
}
