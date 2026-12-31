//! Connected commands for a protected connection file. Viewer grants stay
//! on their separate, read-only attachment path.
use super::{Reply, active, changed, invalid, parse, status_data, timeout};
use rd_controller::SavedClient;
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

pub struct SavedScope<'a> {
    pub config: &'a Path,
    pub root: Option<&'a Path>,
    pub default_root: &'a Path,
    pub loopback: bool,
    pub interactive: bool,
    pub worker: bool,
}

fn text<'a>(args: &'a Value, key: &str) -> io::Result<&'a str> {
    args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .ok_or_else(|| invalid("Expected nonempty text without NUL."))
}

fn stroke(value: &Value) -> bool {
    let bounded = |key: &str, min| {
        value[key]
            .as_u64()
            .is_some_and(|n| (min..=1000).contains(&n))
    };
    value.as_object().is_some_and(|o| o.len() == 3)
        && bounded("start", 0)
        && bounded("duration", 1)
        && value["points"].as_array().is_some_and(|points| {
            (1..=128).contains(&points.len())
                && points.iter().all(|p| {
                    p.as_array().is_some_and(|pair| {
                        pair.len() == 2
                            && pair
                                .iter()
                                .all(|n| n.as_u64().is_some_and(|n| n <= i32::MAX as u64))
                    })
                })
        })
}

// Validate before reading the grant. Only mapped phone gestures may enter
// ui.input, and only after the receiver explicitly advertises inputAllowed.
fn validate(op: &str, request: &Value) -> io::Result<Option<Value>> {
    let args = &request["args"];
    let count = match request.get("args") {
        None => 0,
        Some(Value::Object(m)) => m.len(),
        _ => return Err(invalid("args must be an object.")),
    };
    match (op, count) {
        ("upload" | "download", 2) => {
            if !Path::new(text(args, "localPath")?).is_absolute() {
                return Err(invalid(
                    "localPath must be an absolute path on the controlling device.",
                ));
            }
            text(args, "remotePath")?;
        }
        ("command", 2) => {
            text(args, "file")?;
            if !args["arguments"].as_array().is_some_and(|list| {
                list.len() <= 128
                    && list
                        .iter()
                        .all(|s| s.as_str().is_some_and(|v| !v.contains('\0')))
            }) {
                return Err(invalid(
                    "arguments must be an array of at most 128 strings without NUL.",
                ));
            }
        }
        ("android.text", 1) => {
            let s = args["text"]
                .as_str()
                .filter(|s| (1..=8192).contains(&s.encode_utf16().count()) && !s.contains('\0'))
                .ok_or_else(|| invalid("Invalid Android text."))?;
            return Ok(Some(json!({"kind":"text","text":s})));
        }
        ("android.key", 1) => {
            let key = text(args, "key")?;
            let vk = match key {
                "back" | "home" | "overview" | "notifications" | "quick_settings" => {
                    return Ok(Some(json!({"kind":"system","action":key})));
                }
                "backspace" => 8,
                "tab" => 9,
                "enter" => 13,
                "delete" => 46,
                "left" => 37,
                "up" => 38,
                "right" => 39,
                "down" => 40,
                _ => return Err(invalid("Unsupported Android key.")),
            };
            return Ok(Some(
                json!({"kind":"batch","events":[{"kind":"keyDown","virtualKey":vk},{"kind":"keyUp","virtualKey":vk}]}),
            ));
        }
        ("android.touch", 2) => {
            let layout = text(args, "layoutId")?;
            if layout.len() != 36
                || !rd_local_api::uuid(layout)
                || !args["strokes"].as_array().is_some_and(|items| {
                    (1..=10).contains(&items.len()) && items.iter().all(stroke)
                })
            {
                return Err(invalid("Invalid Android gesture."));
            }
            return Ok(Some(
                json!({"kind":"touch","layoutId":layout,"strokes":args["strokes"]}),
            ));
        }
        _ => {
            parse(op, request)?;
        }
    }
    Ok(None)
}

fn outcome(reply: &Reply<'_>, raw: &Value, op: &str) -> Value {
    let rpc = raw["ok"] == true;
    let data = &raw["data"];
    let exit = &data["exitCode"];
    let mut result = json!({"id":reply.id,"targetId":reply.target,"machine":reply.machine,"ok":rpc,
        "data":data,"error":raw["error"],"message":raw["message"],"rpcOk":rpc,"exitCode":exit});
    if rpc && op == "command" && exit != 0 {
        result["ok"] = false.into();
        result["error"] = "command_failed".into();
        result["message"] = "The remote command did not exit successfully.".into();
    } else if rpc && op == "ui.input" && data["applied"] != true {
        result["ok"] = false.into();
        result["error"] = "input_rejected".into();
        result["message"] =
            "Check the latest screenshot, layout and focus before acting again.".into();
    }
    result
}

// The connected interface historically treats this name as a user command.
// Validate the receiver's restrictions for both names before forwarding.
fn connected_operation(op: &str) -> &str {
    if op == "maintenance.session" {
        "command"
    } else {
        op
    }
}

impl SavedScope<'_> {
    pub fn dispatch(&self, request: &Value, cancel: Arc<AtomicBool>) -> Value {
        let mut reply = Reply::for_request(request);
        let result = (|| {
            let seconds = timeout(request)?;
            active(&cancel)?;
            let op = request["operation"]
                .as_str()
                .ok_or_else(|| invalid("Expected an operation name."))?;
            if op.starts_with("local.") {
                if self.root.is_some() && !self.loopback {
                    return Err(invalid(
                        "An isolated local workspace requires --loopback-only and --data-root.",
                    ));
                }
                let scope = if self.loopback {
                    Some(
                        self.root
                            .filter(|r| !r.as_os_str().is_empty())
                            .ok_or_else(|| invalid("Missing isolated desktop root."))?,
                    )
                } else {
                    None
                };
                return rd_local_api::local_request(
                    request,
                    scope,
                    cancel.clone(),
                    self.interactive,
                );
            }
            if op == "reports" {
                return super::connected(request, self.root.unwrap_or(self.default_root), &cancel)
                    .unwrap();
            }
            if self.loopback {
                return Err(invalid(
                    "An isolated local workspace cannot open a remote connection.",
                ));
            }
            let input = validate(connected_operation(op), request)?;
            let expected = reply.target.as_deref().unwrap_or_default();
            if !(rd_local_api::remote_id(expected) || (op == "status" && expected.is_empty())) {
                return Err(invalid("Call remote_status first and supply its targetId."));
            }
            // Re-read the protected connection for every worker line. Never
            // reload between the status check and the operation it authorizes.
            let scope = if self.worker {
                Some(
                    self.root
                        .or_else(|| self.config.parent())
                        .ok_or_else(|| invalid("Missing controller root."))?,
                )
            } else {
                self.root
            };
            let client = SavedClient::load(self.config, scope)?;
            if !expected.is_empty()
                && expected.split_once('.').map(|x| x.0) != Some(client.connection_id().as_str())
            {
                return Err(changed());
            }
            let (done, timer) = mpsc::channel::<()>();
            thread::scope(|scope| {
                let signal = cancel.clone();
                scope.spawn(move || {
                    if matches!(
                        timer.recv_timeout(Duration::from_secs(seconds)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        signal.store(true, Ordering::Release);
                    }
                });
                let result = self.run(
                    &client,
                    &mut reply,
                    op,
                    request.get("args").cloned().unwrap_or_else(|| json!({})),
                    input,
                    (seconds as i32, &cancel),
                );
                drop(done);
                result
            })
        })();
        match result {
            Ok(value) => value,
            Err(error) => reply.finish(Err(error), &cancel),
        }
    }

    fn run(
        &self,
        client: &SavedClient,
        reply: &mut Reply<'_>,
        op: &str,
        args: Value,
        input: Option<Value>,
        (seconds, cancel): (i32, &AtomicBool),
    ) -> io::Result<Value> {
        let probe = |op| {
            client.connected_call(
                op,
                json!({}),
                &crate::request_id()?,
                seconds.min(15),
                cancel,
            )
        };
        let response = probe("session.heartbeat")?;
        if response["ok"] != true {
            return Ok(outcome(reply, &response, op));
        }
        let hb = &response["data"];
        let phone = client.is_android();
        if hb["session"]["connected"] != true || phone && hb["session"]["ready"] != true {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if phone != (hb["platform"] == "android") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let target = client
            .target_id(hb)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        let mismatch = reply.target.as_ref().is_some_and(|t| t != &target);
        reply.target = Some(target);
        if mismatch {
            return Err(changed());
        }
        let details;
        let status =
            if !phone && (op == "status" || hb["machine"].as_str().is_none_or(str::is_empty)) {
                details = probe("status")?;
                if details["ok"] != true {
                    return Ok(outcome(reply, &details, op));
                }
                &details["data"]
            } else {
                hb
            };
        let name = status["machine"]
            .as_str()
            .filter(|m| !m.trim().is_empty())
            .ok_or(io::ErrorKind::InvalidData)?;
        reply.machine = Some(name.to_owned());
        let state = status_data(hb, status, name);
        active(cancel)?;
        if op == "status" {
            return Ok(outcome(reply, &json!({"ok":true,"data":state}), op));
        }
        if let Some(input) = input {
            if !phone {
                return Err(io::ErrorKind::Unsupported.into());
            }
            if hb["inputAllowed"] != true {
                return Ok(outcome(
                    reply,
                    &json!({"ok":false,"error":"input_disabled","message":"View only. Enable Remote Debugger touch control in Android Accessibility settings."}),
                    op,
                ));
            }
            return Ok(outcome(
                reply,
                &client.connected_call("ui.input", input, reply.id, seconds, cancel)?,
                "ui.input",
            ));
        }
        if phone && op != "screenshot" {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if !phone && state["ready"] != true {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if !phone {
            let tools = rd_controller::ToolAvailability::from_heartbeat(hb);
            tools.require(op)?;
            tools.require(connected_operation(op))?;
        }
        let op = connected_operation(op);
        if matches!(op, "upload" | "download") {
            let local = Path::new(text(&args, "localPath")?);
            let remote = text(&args, "remotePath")?;
            let data = if op == "upload" {
                client.upload(local, remote, cancel, self.default_root)?
            } else {
                client.download(remote, local, cancel)?
            };
            return Ok(outcome(reply, &json!({"ok":true,"data":data}), op));
        }
        let raw = client.connected_call(op, args, reply.id, seconds, cancel);
        if op == "command"
            && raw.as_ref().is_err_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                )
            })
        {
            let _ = client.connected_call(
                "cancel",
                json!({"id":reply.id}),
                &crate::request_id()?,
                5,
                &AtomicBool::new(false),
            );
        }
        Ok(outcome(reply, &raw?, op))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_operations_are_validated_before_the_connection_is_opened() {
        let dir = std::env::temp_dir();
        let config = dir.join(rd_local_api::identifier().unwrap());
        let client = SavedScope {
            config: &config,
            root: None,
            default_root: &dir,
            interactive: false,
            loopback: false,
            worker: false,
        };
        let run = |op, args: Value| {
            client.dispatch(
                &json!({"id":crate::request_id().unwrap(),"operation":op,"args":args}),
                Arc::new(AtomicBool::new(false)),
            )
        };
        for (op, args) in [
            ("status", json!({"extra":true})),
            ("command", json!({"file":"x","arguments":[]})),
            (
                "download",
                json!({"localPath":"relative","remotePath":"file"}),
            ),
            ("ui.input", json!({})),
            ("local.connect", json!({})),
            ("android.text", json!({"text":"bad\0"})),
        ] {
            assert_eq!(run(op, args)["error"], "invalid_request", "{op}");
        }
        assert_eq!(run("status", json!({}))["error"], "not_connected");
        for (loopback, op) in [(true, "status"), (false, "local.status")] {
            let scoped = SavedScope {
                loopback,
                root: Some(&dir),
                ..client
            };
            let request = json!({"id":crate::request_id().unwrap(), "operation":op});
            let reply = scoped.dispatch(&request, Arc::new(AtomicBool::new(false)));
            assert_eq!(reply["error"], "invalid_request");
        }
    }
    #[test]
    fn successful_transport_requires_command_exit_or_gesture_acceptance() {
        let reply = Reply::for_request(&Value::Null);
        let raw = json!({"ok":true,"data":{"exitCode":3,"applied":false}});
        let error = outcome(&reply, &raw, "command");
        assert_eq!(error["rpcOk"], true);
        assert_eq!(error["ok"], false);
        assert_eq!(error["exitCode"], 3);
        assert_eq!(outcome(&reply, &raw, "ui.input")["error"], "input_rejected");
        let mut req = json!({"args":{"layoutId":crate::request_id().unwrap(),"strokes":[{"start":0,"duration":250,"points":[[12,34]]}]}});
        assert_eq!(
            validate("android.touch", &req).unwrap().unwrap()["kind"],
            "touch"
        );
        req["args"]["strokes"][0]["points"][0][0] = (-1).into();
        assert!(validate("android.touch", &req).is_err());
    }
}
