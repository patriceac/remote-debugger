//! The calling thread owns CLI input, cancellation, dispatch and output. Only
//! the signed client can open a scoped or managed transport.
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

type Invoke<'a> = dyn Fn(&Value) -> io::Result<Value> + 'a;
type Output = io::Result<(i32, String)>;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn output(reply: Value) -> Output {
    Ok((i32::from(reply["ok"] != true), format!("{reply}\r\n")))
}

fn ready(invoke: &Invoke<'_>) -> io::Result<()> {
    let state = invoke(&json!({"action":"heartbeat"}))?;
    if state["compatible"] == true {
        return Ok(());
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
    invoke(&json!({"action":"sync"}))?;
    Ok(())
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

fn parse(line: &Value) -> io::Result<Value> {
    let text = line
        .as_str()
        .ok_or_else(|| invalid("Missing CLI request."))?;
    serde_json::from_str(text).map_err(|_| invalid("Invalid request JSON."))
}

fn call(line: &Value, invoke: &Invoke<'_>, cancelled: &dyn Fn() -> bool) -> Output {
    let request = parse(line)?;
    if !request.is_object() {
        return Err(invalid("Expected a request object."));
    }
    let op = match &request["operation"] {
        Value::Null => "",
        Value::String(value) => value.as_str(),
        _ => return Err(invalid("Expected an operation name.")),
    };
    if matches!(op, "pair" | "screen.stream") {
        return Err(invalid("Use the dedicated pair or stream CLI verb."));
    }
    let id = match &request["id"] {
        Value::Null => rd_desktop_cli::request_id()?.into(),
        Value::String(value) => json!(value),
        _ => return Err(invalid("Expected a request id.")),
    };
    let seconds = match request.get("timeoutSeconds") {
        None => 60,
        Some(n) => n
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| invalid("Invalid timeoutSeconds."))?,
    };
    if needs_session(op) {
        ready(invoke)?;
    }
    // Preserve the original args JSON, including integer and decimal precision.
    let result =
        invoke(&json!({"action":"call","operation":op,"id":id,"seconds":seconds,"line":line}));
    if let Err(e) = &result
        && e.kind() == io::ErrorKind::Interrupted
        && cancelled()
    {
        let _ = invoke(&json!({"action":"cancelCall","id":id}));
    }
    output(result?)
}

// Read redirected workers on the host thread. Peek only the borrowed input
// pipe so a completed reply can be emitted even when the next line is partial.
// No detached reader may outlive a temporarily staged application DLL.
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

fn finish(invoke: &Invoke<'_>, cancel: bool) -> io::Result<Value> {
    let signal = if cancel {
        invoke(&json!({"action":"cancelWorker"}))
    } else {
        Ok(Value::Null)
    };
    let reply = invoke(&json!({"action":"drain"}))?;
    signal?;
    Ok(reply)
}

fn flush(invoke: &Invoke<'_>, active: &mut Option<String>, cancel: bool) -> io::Result<()> {
    if active.take().is_some() {
        let reply = finish(invoke, cancel)?;
        if !rd_desktop_cli::console::write(&format!("{reply}\r\n")) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
    }
    Ok(())
}

fn worker(invoke: &Invoke<'_>, cancelled: &dyn Fn() -> bool) -> Output {
    let mut input = Input::open()?;
    let pipe = input.pipe.is_some();
    let mut active = None;
    let result = read_worker(invoke, &mut active, |pending| {
        input.read(true, rd_desktop_cli::WORKER_LINE_BYTES, || {
            check(cancelled)?;
            if pending.is_some() && (!pipe || invoke(&json!({"action":"complete"}))? == true) {
                flush(invoke, pending, false)?;
            }
            Ok(())
        })
    });
    flush(invoke, &mut active, true)?;
    result
}

fn read_worker(
    invoke: &Invoke<'_>,
    active: &mut Option<String>,
    mut next: impl FnMut(&mut Option<String>) -> io::Result<Option<String>>,
) -> Output {
    while let Some(text) = next(active)? {
        let request = rd_desktop_cli::parse_worker_line(&text)?;
        if let Some(cancel) = request.get("cancel") {
            if !cancel.is_null() && !cancel.is_string() {
                return Err(invalid("Expected a cancellation id."));
            }
            if active.is_some() && cancel.as_str() == active.as_deref() {
                invoke(&json!({"action":"cancelWorker"}))?;
            }
            continue;
        }
        flush(invoke, active, false)?;
        let id = match &request["id"] {
            Value::Null => String::new(),
            Value::String(id) => id.clone(),
            _ => return Err(invalid("Expected a request id.")),
        };
        invoke(&json!({"action":"startWorker","line":text}))?;
        *active = Some(id);
    }
    Ok((0, String::new()))
}

fn unscoped(job: &Value) -> bool {
    job["root"].is_null() && job["connection"].is_null() && job["loopback"] != true
}

fn native_owner(job: &Value) -> bool {
    unscoped(job) && !rd_local_api::installed_panel_running(env!("CARGO_PKG_VERSION"))
}

fn connected(
    job: &Value,
    root: &Path,
    line: Value,
    input: Option<Input>,
    invoke: &Invoke<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Output {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut request = parse(&line)?;
    if !request.is_object() {
        return Err(invalid("Expected a request object."));
    }
    let interrupted = || -> io::Result<bool> {
        Ok(cancelled()
            || match &input {
                Some(source) => source.available()?.is_none(),
                None => false,
            })
    };
    let operation = request["operation"].as_str().unwrap_or_default();
    if native_owner(job)
        && !operation.starts_with("local.")
        && (operation == "reports" || rd_controller::Controller::native_grant(root)?)
    {
        if request.get("id").is_none() {
            request["id"] = rd_desktop_cli::request_id()?.into();
        }
        let cancel = AtomicBool::new(interrupted()?);
        let reply = std::thread::scope(|scope| -> io::Result<Value> {
            let handle = scope.spawn(|| rd_desktop_cli::connected(&request, root, &cancel));
            while !handle.is_finished() {
                if interrupted()? {
                    cancel.store(true, Ordering::Release);
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            handle
                .join()
                .map_err(|_| io::Error::other("Connected request stopped."))?
                .unwrap_or_else(|| {
                    Err(invalid(
                        "This operation is unavailable on the native trial session.",
                    ))
                })
        })?;
        return output(reply);
    }
    invoke(&json!({"action":"connected","line":line}))?;
    let result = (|| -> io::Result<bool> {
        while input.is_some() && invoke(&json!({"action":"complete"}))? != true {
            if interrupted()? {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        Ok(false)
    })();
    let reply = finish(invoke, !matches!(result, Ok(false)))?;
    result?;
    output(reply)
}

pub(super) fn run(
    job: &Value,
    invoke: &Invoke<'_>,
    cancelled: &dyn Fn() -> bool,
    root: &Path,
) -> Output {
    let op = job["operation"]
        .as_str()
        .ok_or_else(|| invalid("Missing CLI operation."))?;
    if op == "Worker" {
        if native_owner(job) && rd_controller::Controller::native_grant(root)? {
            let mut input = Input::open()?;
            let status = rd_desktop_cli::run_worker_with(root, || {
                input
                    .read(true, rd_desktop_cli::WORKER_LINE_BYTES, || check(cancelled))?
                    .as_deref()
                    .map(rd_desktop_cli::parse_worker_line)
                    .transpose()
            });
            return Ok((status, String::new()));
        }
        return worker(invoke, cancelled);
    }
    if op == "Call" && job["nativeCall"] == true && unscoped(job) {
        let path = job["request"]
            .as_str()
            .ok_or_else(|| invalid("Missing CLI request."))?;
        let stdin = || {
            Input::open()?
                .read(false, 8 * 1024 * 1024, || check(cancelled))?
                .ok_or_else(|| invalid("Missing CLI request."))
        };
        if let Some(response) = rd_desktop_cli::diagnostic(root, path, stdin, cancelled) {
            return Ok(response);
        }
    }
    if op != "Connected" {
        // Snapshot once before a blocking read so that a later desktop switch
        // cannot redirect a pending call to another machine.
        invoke(&json!({"action":"load"}))?;
    }
    if matches!(op, "Call" | "Connected") {
        let path = job["request"]
            .as_str()
            .ok_or_else(|| invalid("Missing CLI request."))?;
        let monitor = op == "Connected" && job["monitorInput"] == true && path == "-";
        let mut input = None;
        let line = if path == "-" {
            let mut reader = Input::open()?;
            let text = reader
                .read(monitor, 8 * 1024 * 1024, || check(cancelled))?
                .ok_or_else(|| invalid("Missing CLI request."))?;
            if monitor {
                input = Some(reader)
            }
            json!(text)
        } else {
            decode(std::fs::read(path)?)?.into()
        };
        check(cancelled)?;
        return if op == "Call" {
            call(&line, invoke, cancelled)
        } else {
            connected(job, root, line, input, invoke, cancelled)
        };
    }
    if op == "Sync" {
        let result = invoke(&json!({"action":"sync"}))?;
        return output(json!({"ok":true,"synchronization":result}));
    }
    ready(invoke)?;
    match op {
        "Stream" => {
            let report = crate::cli_stream::collect(job, invoke, cancelled)?.to_string();
            if let Some(path) = job["report"].as_str().filter(|s| !s.is_empty()) {
                check(cancelled)?;
                std::fs::write(path, &report)?;
            }
            Ok((0, format!("{report}\r\n")))
        }
        "Screenshot" => {
            let start = Instant::now();
            let frame = invoke(&json!({"action":"screenshot"}))?;
            check(cancelled)?;
            let path = job["file"]
                .as_str()
                .ok_or_else(|| invalid("Missing screenshot file."))?;
            output(rd_desktop_cli::save_screenshot(&frame, path, start)?)
        }
        "Upload" => {
            let data = invoke(&json!({"action":"upload"}))?;
            output(json!({"ok":true,"data":data}))
        }
        "Download" => {
            invoke(&json!({"action":"download"}))?;
            output(json!({"ok":true,"file":job["file"]}))
        }
        _ => Err(invalid("Unknown remote operation.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque};

    #[test]
    fn only_a_legacy_windows_heartbeat_can_trigger_sync_before_transfer() {
        let actions = RefCell::new(Vec::new());
        let job = json!({"operation":"Upload"});
        for android in [true, false] {
            let result = run(
                &job,
                &|q| {
                    actions
                        .borrow_mut()
                        .push(q["action"].as_str().unwrap().to_owned());
                    Ok(json!({"android":android,"legacy":true,"compatible":false}))
                },
                &|| false,
                &std::env::temp_dir(),
            );
            if android {
                assert!(result.is_err());
                assert_eq!(actions.take(), ["load", "heartbeat"]);
            } else {
                assert_eq!(result.unwrap().0, 0);
                assert_eq!(actions.take(), ["load", "heartbeat", "sync", "upload"]);
            }
        }
    }

    #[test]
    fn worker_cancels_only_its_active_id_and_drains_before_next_job() {
        let mut lines = VecDeque::from([r#"{"id":"a"}"#, r#"{"cancel":"b"}"#, r#"{"cancel":"a"}"#]);
        let actions = RefCell::new(Vec::new());
        let invoke = |q: &Value| {
            actions
                .borrow_mut()
                .push(q["action"].as_str().unwrap().to_owned());
            Ok(Value::Null)
        };
        let mut active = None;
        let result = read_worker(&invoke, &mut active, |_| {
            Ok(lines.pop_front().map(str::to_owned))
        })
        .unwrap();
        assert_eq!(result, (0, String::new()));
        assert_eq!(active.as_deref(), Some("a"));
        finish(&invoke, true).unwrap();
        assert_eq!(
            actions.take(),
            ["startWorker", "cancelWorker", "cancelWorker", "drain"]
        );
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
    fn cancelled_call_preserves_request_id_and_never_retries() {
        let line = json!(r#"{"id":"abc","operation":"status"}"#);
        let actions = RefCell::new(Vec::new());
        let result = call(
            &line,
            &|q| {
                assert_eq!(q["id"], "abc");
                actions
                    .borrow_mut()
                    .push(q["action"].as_str().unwrap().to_owned());
                Err(io::ErrorKind::Interrupted.into())
            },
            &|| true,
        );
        assert!(result.is_err());
        assert_eq!(actions.take(), ["call", "cancelCall"]);
        for op in ["pair", "screen.stream"] {
            assert!(
                call(
                    &json!(json!({"operation":op}).to_string()),
                    &|_| panic!(),
                    &|| false
                )
                .is_err()
            );
        }
    }
}
