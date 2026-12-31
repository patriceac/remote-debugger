//! Newline-delimited connected CLI. Keep stdin on the calling thread
//! so a cancellation can reach the one active request without a second client.
use crate::attached;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

type Cancel = Arc<AtomicBool>;
const LINE_LIMIT: usize = 2 * 1024 * 1024;
// At most three UTF-8 bytes per UTF-16 unit, plus BOM, CRLF and overflow.
pub const WORKER_LINE_BYTES: usize = LINE_LIMIT * 3 + 6;
const INVALID: &str = "Invalid worker request JSON.";

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn read(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut bytes = Vec::new();
    if input
        .take(WORKER_LINE_BYTES as u64)
        .read_until(b'\n', &mut bytes)?
        == 0
    {
        return Ok(None);
    }
    parse_worker_line(str::from_utf8(&bytes).map_err(|_| invalid(INVALID))?).map(Some)
}

pub fn parse_worker_line(line: &str) -> io::Result<Value> {
    let line = line.strip_prefix('\u{feff}').unwrap_or(line);
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.encode_utf16().count() > LINE_LIMIT {
        return Err(invalid("Worker request exceeds 2 MiB."));
    }
    let request: Value = serde_json::from_str(line).map_err(|_| invalid(INVALID))?;
    if !request.is_object() {
        return Err(invalid(INVALID));
    }
    Ok(request)
}

fn dispatch(root: &Path, request: &Value, cancel: Cancel) -> Value {
    dispatch_for(root, request, cancel, None)
}

fn dispatch_for(root: &Path, request: &Value, cancel: Cancel, viewer: Option<&str>) -> Value {
    // Always check the operation before loading a saved grant. Never forward a
    // worker line to a different process or retain an attachment across lines.
    let result = match request["operation"].as_str() {
        Some("local.status" | "local.devices") => {
            rd_local_api::worker_local_read(request, cancel.clone())
        }
        _ => attached::connected_for(request, root, &cancel, viewer).unwrap_or_else(|| {
            Err(invalid(
                "This operation is not exposed by the connected-session interface.",
            ))
        }),
    };
    result.unwrap_or_else(|error| attached::failure(request, error, &cancel))
}

fn write(output: &mut impl Write, reply: &Value) -> io::Result<()> {
    write!(output, "{reply}\r\n")?;
    output.flush()
}

fn serve(
    mut next: impl FnMut() -> io::Result<Option<Value>>,
    output: &mut (impl Write + Send),
    handle: impl Fn(&Value, Cancel) -> Value + Send,
) -> io::Result<()> {
    thread::scope(|scope| {
        let (post, queue) = mpsc::sync_channel::<(Value, Cancel)>(0);
        let mut pending: Option<(String, Cancel)> = None;
        let worker =
            thread::Builder::new()
                .name("rd-read".into())
                .spawn_scoped(scope, move || {
                    for (request, cancel) in queue {
                        write(output, &handle(&request, cancel))?;
                    }
                    Ok::<_, io::Error>(())
                })?;
        let input_result = (|| {
            while let Some(mut request) = next()? {
                if let Some(cancelled) = request.get("cancel") {
                    let id = cancelled.as_str().ok_or_else(|| invalid(INVALID))?;
                    if let Some((active, signal)) = &pending
                        && id == active
                    {
                        signal.store(true, Ordering::Release);
                    }
                    continue;
                }
                if request.get("id").is_none() {
                    request["id"] = crate::request_id()?.into();
                }
                if request.get("timeoutSeconds").is_none() {
                    request["timeoutSeconds"] = 60.into();
                }
                let id = request["id"].as_str().unwrap_or_default().to_owned();
                let cancel = Arc::new(AtomicBool::new(false));
                // A zero-capacity queue admits a line only once its predecessor
                // has completed and flushed its response.
                if post.send((request, cancel.clone())).is_err() {
                    break;
                }
                pending = Some((id, cancel));
            }
            Ok(())
        })();
        if let Some((_, cancel)) = pending {
            cancel.store(true, Ordering::Release);
        }
        drop(post);
        worker
            .join()
            .map_err(|_| io::Error::other("Worker stopped."))??;
        input_result
    })
}

/// Only for the unscoped, native cli connected --worker invocation.
pub fn run_worker(root: &Path) -> i32 {
    let mut input = io::stdin().lock();
    if let Ok(Some(id)) = rd_controller::Controller::native_connection_id(root) {
        return run_worker_with(root, &id, || read(&mut input));
    }
    run_worker_dispatch(
        || read(&mut input),
        |request, cancel| dispatch(root, request, cancel),
    )
}

pub(super) fn bound(root: &Path, id: &str) -> i32 {
    let mut input = io::stdin().lock();
    run_worker_with(root, id, || read(&mut input))
}

pub fn run_worker_with(
    root: &Path,
    viewer: &str,
    next: impl FnMut() -> io::Result<Option<Value>>,
) -> i32 {
    run_worker_dispatch(next, |request, cancel| {
        dispatch_for(root, request, cancel, Some(viewer))
    })
}

pub fn run_worker_dispatch(
    next: impl FnMut() -> io::Result<Option<Value>>,
    handle: impl Fn(&Value, Cancel) -> Value + Send,
) -> i32 {
    let mut output = io::stdout();
    match serve(next, &mut output, handle) {
        Ok(()) => 0,
        Err(e) => {
            let _ = write(
                &mut output,
                &json!({"ok":false,"error":"transport_or_input","message":e.to_string()}),
            );
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "12345678-9abc-4abc-8def-123456789abc";

    #[test]
    fn cancelling_the_active_read_does_not_consume_or_replay_the_next_line() -> io::Result<()> {
        let first = json!({"id":ID,"operation":"reports"});
        let input = format!("{first}\r\n{{\"cancel\":\"{ID}\"}}\n{{\"operation\":\"reports\"}}\n");
        let mut output = Vec::new();
        let mut reader = input.as_bytes();
        serve(
            || read(&mut reader),
            &mut output,
            |request, signal| {
                assert_eq!(request["timeoutSeconds"], 60);
                if request["id"] == ID {
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    while !signal.load(Ordering::Acquire) {
                        assert!(std::time::Instant::now() < until);
                        thread::yield_now();
                    }
                    attached::failure(request, io::ErrorKind::Interrupted.into(), &signal)
                } else {
                    json!({"id":request["id"], "ok":true})
                }
            },
        )?;
        let replies: Vec<Value> = output
            .as_slice()
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["id"], ID);
        assert_eq!(replies[0]["error"], "cancelled_or_timeout");
        assert!(rd_local_api::uuid(replies[1]["id"].as_str().unwrap()));
        assert_eq!(replies[1]["ok"], true);
        Ok(())
    }

    #[test]
    fn invalid_or_out_of_scope_requests_cannot_reach_a_grant_or_desktop() {
        let request = json!({"id":ID,"operation":"status"});
        let reply = dispatch(Path::new(""), &request, Arc::new(AtomicBool::new(false)));
        assert_eq!(reply["error"], "not_connected");
        for operation in [
            "local.view",
            "local.connect",
            "local.end_support",
            "local.viewer_frame",
            "local.viewer_key",
            "local.viewer_click",
            "upload",
            "download",
            "screenshot",
            "command",
            "maintenance.session",
            "android.touch",
            "android.text",
            "auto-wan",
        ] {
            let request = json!({"id":ID,"operation":operation});
            let reply = dispatch(Path::new(""), &request, Arc::new(AtomicBool::new(false)));
            assert_eq!(reply["error"], "invalid_request");
            assert_eq!(reply["id"], ID);
        }
        let too_long = "x".repeat(LINE_LIMIT + 1);
        assert_eq!(
            read(&mut too_long.as_bytes()).unwrap_err().to_string(),
            "Worker request exceeds 2 MiB."
        );
        assert!(read(&mut "[]\n".as_bytes()).is_err());
    }
}
