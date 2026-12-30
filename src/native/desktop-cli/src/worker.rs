//! Newline-delimited, read-only connected CLI. Keep stdin on the calling thread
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
const INVALID: &str = "Invalid worker request JSON.";

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn read(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    // ConnectedWorker measures UTF-16 code units. A unit takes at most three
    // UTF-8 bytes. Bound the reader even if a writer never sends a delimiter.
    let mut bytes = Vec::new();
    if input
        .take((LINE_LIMIT * 3 + 6) as u64)
        .read_until(b'\n', &mut bytes)?
        == 0
    {
        return Ok(None);
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    let line = str::from_utf8(bytes).map_err(|_| invalid(INVALID))?;
    if line.encode_utf16().count() > LINE_LIMIT {
        return Err(invalid("Worker request exceeds 2 MiB."));
    }
    let mut request: Value = serde_json::from_str(line).map_err(|_| invalid(INVALID))?;
    if !request.is_object() {
        return Err(invalid(INVALID));
    }
    if request.get("cancel").is_none() {
        if request.get("id").is_none() {
            let id = rd_local_api::identifier()?;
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
    }
    Ok(Some(request))
}

fn dispatch(root: &Path, request: &Value, cancel: Cancel) -> Value {
    // Always check the operation before loading a saved grant. Never forward a
    // worker line to a different process or retain an attachment across lines.
    let result = match request["operation"].as_str() {
        Some("local.status" | "local.devices") => {
            rd_local_api::worker_local_read(request, cancel.clone())
        }
        Some("reports" | "status" | "system" | "processes" | "process.info" | "file.info") => {
            attached::connected(request, root, &cancel).unwrap_or_else(|| Err(invalid(INVALID)))
        }
        _ => Err(invalid(
            "This operation is not exposed by the connected-session interface.",
        )),
    };
    result.unwrap_or_else(|error| attached::failure(request, error, &cancel))
}

fn write(output: &mut impl Write, reply: &Value) -> io::Result<()> {
    write!(output, "{reply}\r\n")?;
    output.flush()
}

fn serve(
    mut input: impl BufRead,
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
            while let Some(request) = read(&mut input)? {
                if let Some(cancelled) = request.get("cancel") {
                    let id = cancelled.as_str().ok_or_else(|| invalid(INVALID))?;
                    if let Some((active, signal)) = &pending
                        && id == active
                    {
                        signal.store(true, Ordering::Release);
                    }
                    continue;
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
    let mut output = io::stdout();
    match serve(io::stdin().lock(), &mut output, |request, cancel| {
        dispatch(root, request, cancel)
    }) {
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
        serve(input.as_bytes(), &mut output, |request, signal| {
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
        })?;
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
