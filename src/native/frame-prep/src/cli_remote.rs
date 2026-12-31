//! Remote CLI policy. The signed host retains the authenticated transport,
//! console handles and one asynchronous connected-session request.
use serde_json::{Value, json};
use std::{io, time::Instant};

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
        Value::Null => invoke(&json!({"action":"newId"}))?,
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

fn worker(invoke: &Invoke<'_>) -> Output {
    let mut active: Option<String> = None;
    let result = read_worker(invoke, &mut active);
    // Flush the outstanding reply before the CLI emits any reader error.
    if active.is_some() {
        let cancel = invoke(&json!({"action":"cancelWorker"}));
        invoke(&json!({"action":"drain"}))?;
        cancel?;
    }
    result
}

fn read_worker(invoke: &Invoke<'_>, active: &mut Option<String>) -> Output {
    loop {
        let line = invoke(&json!({"action":"line"}))?;
        if line.is_null() {
            return Ok((0, String::new()));
        }
        let text = line
            .as_str()
            .ok_or_else(|| invalid("Invalid worker input."))?;
        if text.encode_utf16().count() > 2 * 1024 * 1024 {
            return Err(invalid("Worker request exceeds 2 MiB."));
        }
        let request = parse(&line)?;
        if !request.is_object() {
            return Err(invalid("Expected a worker request object."));
        }
        if let Some(cancel) = request.get("cancel") {
            if !cancel.is_null() && !cancel.is_string() {
                return Err(invalid("Expected a cancellation id."));
            }
            if active.is_some() && cancel.as_str() == active.as_deref() {
                invoke(&json!({"action":"cancelWorker"}))?;
            }
            continue;
        }
        if active.take().is_some() {
            invoke(&json!({"action":"drain"}))?;
        }
        let id = match &request["id"] {
            Value::Null => String::new(),
            Value::String(id) => id.clone(),
            _ => return Err(invalid("Expected a request id.")),
        };
        invoke(&json!({"action":"startWorker","line":line}))?;
        *active = Some(id);
    }
}

pub(super) fn run(job: &Value, invoke: &Invoke<'_>, cancelled: &dyn Fn() -> bool) -> Output {
    let op = job["operation"]
        .as_str()
        .ok_or_else(|| invalid("Missing CLI operation."))?;
    if op == "Worker" {
        return worker(invoke);
    }
    if op != "Connected" {
        // Snapshot once before a blocking read so that a later desktop switch
        // cannot redirect a pending call to another machine.
        invoke(&json!({"action":"load"}))?;
    }
    if matches!(op, "Call" | "Connected") {
        let monitor = op == "Connected" && job["monitorInput"] == true && job["request"] == "-";
        let action = if job["request"] != "-" {
            "file"
        } else if monitor {
            "line"
        } else {
            "stdin"
        };
        let line = invoke(&json!({"action":action}))?;
        if op == "Call" {
            return call(&line, invoke, cancelled);
        }
        parse(&line)?;
        if monitor {
            invoke(&json!({"action":"watch"}))?;
        }
        return output(invoke(&json!({"action":"connected","line":line}))?);
    }
    if op == "Sync" {
        let result = invoke(&json!({"action":"sync"}))?;
        return output(json!({"ok":true,"synchronization":result}));
    }
    ready(invoke)?;
    match op {
        "Stream" => {
            let samples = invoke(&json!({"action":"stream"}))?;
            let report = crate::cli_stream::report(samples)
                .ok_or_else(|| invalid("Invalid stream report."))?
                .to_string();
            if let Some(path) = job["report"].as_str().filter(|s| !s.is_empty()) {
                if cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                std::fs::write(path, &report)?;
            }
            Ok((0, format!("{report}\r\n")))
        }
        "Screenshot" => {
            let start = Instant::now();
            let mut frame = invoke(&json!({"action":"screenshot"}))?;
            if !frame.is_object() {
                return Err(invalid("Missing screenshot metadata."));
            }
            frame["ok"] = json!(true);
            frame["file"] = job["file"].clone();
            frame["roundTripMs"] = json!(start.elapsed().as_secs_f64() * 1000.);
            output(frame)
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
        let lines = RefCell::new(VecDeque::from([
            json!(r#"{"id":"a"}"#),
            json!(r#"{"cancel":"b"}"#),
            json!(r#"{"cancel":"a"}"#),
            json!(r#"{"id":"b"}"#),
            Value::Null,
        ]));
        let actions = RefCell::new(Vec::new());
        let result = worker(&|q| {
            let action = q["action"].as_str().unwrap();
            if action == "line" {
                return Ok(lines.borrow_mut().pop_front().unwrap());
            }
            actions.borrow_mut().push(action.to_owned());
            Ok(Value::Null)
        })
        .unwrap();
        assert_eq!(result, (0, String::new()));
        assert_eq!(
            actions.take(),
            [
                "startWorker",
                "cancelWorker",
                "drain",
                "startWorker",
                "cancelWorker",
                "drain"
            ]
        );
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
