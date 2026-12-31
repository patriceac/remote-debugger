//! One guarded request per launch. The signed application owns the current
//! user's authorization, device pinning, session and file transfer protocol.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    io::{self, Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::ERROR_BROKEN_PIPE, System::Pipes::PeekNamedPipe};

const MAX_REPLY: usize = 24 * 1024 * 1024;
const CANCEL_GRACE: Duration = Duration::from_secs(7);

fn request_line(request: &Value) -> String {
    // Console.In can inherit an OEM code page. Escape both halves of
    // supplementary characters so the entire JSON line is ASCII.
    let mut line = String::new();
    for unit in request.to_string().encode_utf16() {
        if unit < 128 {
            line.push(unit as u8 as char);
        } else {
            write!(line, "\\u{unit:04x}").unwrap();
        }
    }
    line.push('\n');
    line
}

fn failure(request: &Value, error: &str, message: &str) -> Value {
    json!({"id":request["id"], "targetId":request["targetId"], "machine":null, "data":null,
           "ok":false, "rpcOk":null, "exitCode":null, "error":error, "message":message})
}

fn interrupted(request: &Value, reason: &str) -> Value {
    let op = request["operation"].as_str().unwrap_or_default();
    let message = if op.starts_with("local.") {
        "The call was interrupted. Check local_status before taking any further action."
    } else if op.starts_with("android.") {
        "The call was interrupted. Check the phone screen. Do not replay the input."
    } else {
        "The call was interrupted. Verify the active session before proceeding. Never replay it automatically."
    };
    failure(request, reason, message)
}

fn parse_reply(request: &Value, bytes: &[u8], code: Option<i32>) -> Value {
    if let Ok(reply) = serde_json::from_slice::<Value>(bytes)
        && reply["id"] == request["id"]
        && matches!(
            (reply["ok"].as_bool(), code),
            (Some(true), Some(0)) | (Some(false), Some(1))
        )
    {
        return reply;
    }
    failure(
        request,
        "invalid_reply",
        "Invalid CLI reply or exit status. Remote outcome may be unknown.",
    )
}

// A window launched by the CLI may inherit a writer and outlive the request.
// Read the available bytes, never waiting for that window to close its pipe.
fn drain(
    pipe: &mut (impl Read + AsRawHandle),
    output: &mut Vec<u8>,
    limit: usize,
) -> io::Result<bool> {
    let mut available = 0;
    // SAFETY: this is a live child pipe with one reader. Only the byte count is requested.
    if unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            Ok(false)
        } else {
            Err(error)
        };
    }
    let mut chunk = [0; 8192];
    let mut remaining = available as usize;
    while remaining > 0 {
        let n = remaining.min(chunk.len());
        pipe.read_exact(&mut chunk[..n])?;
        output.extend_from_slice(&chunk[..n.min(limit - output.len())]);
        remaining -= n;
    }
    Ok(available > 0)
}

pub fn call(
    executable: &Path,
    connection: Option<&Path>,
    request: &Value,
    cancel: &AtomicBool,
) -> Value {
    let mut cmd = Command::new(executable);
    cmd.args([
        "cli",
        "connected",
        "--request",
        "-",
        "--cancel-on-stdin-close",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    if let Some(path) = connection {
        cmd.arg("--connection").arg(path);
    }
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let line = request_line(request);
    if cancel.load(Ordering::Acquire) {
        return failure(request, "cancelled", "Cancelled before dispatch.");
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return failure(request, "cli_failed", &e.to_string()),
    };
    let deadline = Instant::now()
        + Duration::from_secs(request["timeoutSeconds"].as_u64().unwrap_or(60).min(300) + 10);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    // A large request can fill the pipe during application startup. Keep the
    // cancellation loop responsive and hold stdin open until cancellation.
    let writer = thread::spawn(move || {
        stdin.write_all(line.as_bytes())?;
        Ok::<_, io::Error>(stdin)
    });
    let (mut bytes, mut errors) = (Vec::new(), Vec::new());
    let mut writer = Some(writer);
    let mut input = None;
    let mut stop = None;
    let mut kill_at = deadline + CANCEL_GRACE;
    let mut burst = Instant::now();
    let status = loop {
        // Check for exit *before* draining so the final reply is always included.
        let status = child.try_wait();
        let progress = drain(&mut stdout, &mut bytes, MAX_REPLY + 1)
            .and_then(|read| drain(&mut stderr, &mut errors, 4096).map(|err| read || err));
        if writer.as_ref().is_some_and(|t| t.is_finished()) {
            input = writer.take().unwrap().join().ok().and_then(Result::ok);
        }
        let now = Instant::now();
        if stop.is_none() {
            if cancel.load(Ordering::Acquire) {
                stop = Some("cancelled");
            } else if bytes.len() > MAX_REPLY {
                stop = Some("output_limit");
            } else if progress.is_err() {
                stop = Some("cli_failed");
            } else if now >= deadline {
                stop = Some("timeout");
            }
            if stop.is_some() {
                kill_at = now + CANCEL_GRACE;
            }
        }
        if stop.is_some() {
            input.take(); // EOF cancels the request, allowing the app to forward cancellation.
        }
        match status {
            Ok(Some(status)) => break Some(status),
            Ok(None) if now < kill_at => {
                if matches!(progress, Ok(true)) {
                    burst = now + Duration::from_millis(1);
                } else if now < burst {
                    thread::yield_now();
                } else {
                    thread::sleep(Duration::from_millis(10));
                }
            }
            _ => {
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    drop(input);
    if let Some(reason) = stop {
        return interrupted(request, reason);
    }
    if bytes.is_empty() {
        let message = String::from_utf8_lossy(&errors);
        return failure(
            request,
            "cli_failed",
            if message.is_empty() {
                "CLI closed. Remote outcome may be unknown; retain this request ID."
            } else {
                &message
            },
        );
    }
    parse_reply(request, &bytes, status.and_then(|s| s.code()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_drain_does_not_wait_for_an_inherited_writer() {
        let (mut reader, mut writer) = io::pipe().unwrap();
        writer.write_all(b"reply\r\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let task = thread::spawn(move || {
            let mut bytes = Vec::new();
            assert!(drain(&mut reader, &mut bytes, 16).unwrap());
            assert!(!drain(&mut reader, &mut bytes, 16).unwrap());
            tx.send(bytes).unwrap();
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            b"reply\r\n"
        );
        drop(writer);
        task.join().unwrap();
    }

    #[test]
    fn unicode_round_trips_as_one_ascii_line() {
        let request = json!({"args":{"text":"Été à Lyon 🏔\n\\u1234"}});
        let line = request_line(&request);
        assert!(line.is_ascii() && line.lines().count() == 1);
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), request);
    }

    #[test]
    fn replies_must_match_request_and_application_exit_status() {
        let req = json!({"id":"one"});
        let ok = br#"{"id":"one","ok":true}"#;
        assert_eq!(parse_reply(&req, ok, Some(0))["ok"], true);
        assert_eq!(parse_reply(&req, ok, Some(1))["error"], "invalid_reply");
        assert_eq!(
            parse_reply(&req, br#"{"id":"other","ok":true}"#, Some(0))["error"],
            "invalid_reply"
        );
        let failed = br#"{"id":"one","ok":false,"error":"not_connected"}"#;
        assert_eq!(parse_reply(&req, failed, Some(1))["error"], "not_connected");
    }
}
