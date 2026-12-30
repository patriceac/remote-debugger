//! A typed, borrowed session has no grant creation or session-end path. Only
//! diagnostics are accepted. Argument errors never fall back to another client.
use crate::reports;
use rd_controller::Controller;
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Debug, PartialEq)]
enum Query<'a> {
    Reports(&'a str),
    Status,
    System,
    Processes,
    Process(u32),
    File(&'a str),
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn parse<'a>(operation: &str, request: &'a Value) -> io::Result<Query<'a>> {
    let args = request.get("args");
    let count = match args {
        Some(Value::Object(map)) => map.len(),
        None => 0,
        _ => return Err(invalid("args must be an object.")),
    };
    let args = &request["args"];
    match (operation, count) {
        ("reports", 0) => Ok(Query::Reports("")),
        ("reports", 1) if args.get("reportId").is_some() => args["reportId"]
            .as_str()
            .filter(|s| s.is_empty() || reports::valid_id(s))
            .map(Query::Reports)
            .ok_or_else(|| invalid("Invalid incident ID.")),
        ("status", 0) => Ok(Query::Status),
        ("system", 0) => Ok(Query::System),
        ("processes", 0) => Ok(Query::Processes),
        ("process.info", 1) => args["pid"]
            .as_u64()
            .filter(|p| (1..=i32::MAX as u64).contains(p))
            .map(|p| Query::Process(p as u32))
            .ok_or_else(|| invalid("pid must be positive.")),
        ("file.info", 1) => args["path"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
            .map(Query::File)
            .ok_or_else(|| invalid("path must be nonempty text without NUL.")),
        _ => Err(invalid("Unexpected operation argument.")),
    }
}

fn active(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

fn status_data(hb: &Value, status: &Value, machine: &str) -> Value {
    let session = &hb["session"];
    if hb["platform"] == "android" {
        json!({"platform":"android","status":{"machine":machine,"platform":"android"},
            "session":session,"inputAllowed":hb["inputAllowed"]==true})
    } else {
        let ready = session["connected"] == true
            && session.get("ready").map_or_else(
                || session["state"].as_str().unwrap_or("connected") == "connected",
                |r| *r == true,
            );
        json!({"platform":"windows","status":status,"session":session,"ready":ready,
            "binaryMatched":hb["binaryMatched"]==true})
    }
}

struct Reply<'a> {
    id: &'a str,
    target: Option<String>,
    machine: Option<String>,
}

impl Reply<'_> {
    fn for_request(request: &Value) -> Reply<'_> {
        Reply {
            id: request["id"].as_str().unwrap_or_default(),
            target: request["targetId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            machine: None,
        }
    }

    fn query(
        &mut self,
        query: Query<'_>,
        root: &Path,
        seconds: u64,
        cancel: &AtomicBool,
    ) -> io::Result<Value> {
        active(cancel)?;
        if let Query::Reports(filter) = query {
            if self.target.is_some() {
                return Err(invalid("Reports require a local target."));
            }
            let data = reports::read(root, filter, cancel, Duration::from_secs(seconds))?;
            self.target = Some("local-reports".into());
            self.machine = Some(rd_local_api::machine_name()?);
            return Ok(data);
        }
        let expected = self.target.as_deref().unwrap_or("");
        if !(rd_local_api::remote_id(expected) || (query == Query::Status && expected.is_empty())) {
            return Err(invalid("Call remote_status first and supply its targetId."));
        }
        // The native controller verifies the current user's encrypted grant,
        // approved device, binary, session process, start and desktop generation.
        // The budget covers attachment and the single diagnostic call together.
        let owner = Controller::open(root)?;
        active(cancel)?;
        let session = owner.attach_saved_for_timeout(expected, Duration::from_secs(seconds))?;
        active(cancel)?;
        let target = session.target_id()?;
        if !expected.is_empty() && expected != target {
            return Err(changed());
        }
        self.target = Some(target.clone());
        let hb = session.latest_heartbeat()?;
        let phone = session.is_android();
        if hb["session"]["connected"] != true || phone && hb["session"]["ready"] != true {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if (hb["platform"] == "android") != phone {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let status;
        let details = if !phone
            && (query == Query::Status || hb["machine"].as_str().is_none_or(str::is_empty))
        {
            status = session.status()?;
            &status
        } else {
            &hb
        };
        let machine = details["machine"]
            .as_str()
            .filter(|m| !m.trim().is_empty())
            .ok_or(io::ErrorKind::InvalidData)?;
        self.machine = Some(machine.to_owned());
        active(cancel)?;
        if session.target_id()? != target {
            return Err(changed());
        }
        let data = match query {
            Query::Status => status_data(&hb, details, machine),
            _ if phone => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "This operation is available only on Windows.",
                ));
            }
            Query::System => session.system()?,
            Query::Processes => session.processes()?,
            Query::Process(pid) => session.process_info(pid)?,
            Query::File(path) => session.file_info(path)?,
            Query::Reports(_) => unreachable!(),
        };
        active(cancel)?;
        if session.target_id()? != target {
            return Err(changed());
        }
        Ok(data)
    }

    fn finish(self, result: io::Result<Value>, cancel: &AtomicBool) -> Value {
        match result.and_then(|data| active(cancel).map(|_| data)) {
            Ok(data) => {
                json!({"id":self.id,"ok":true,"targetId":self.target,"machine":self.machine,
                "data":data,"error":null,"message":null,"rpcOk":true,"exitCode":null})
            }
            Err(error) => {
                use io::ErrorKind::*;
                let remote = rd_controller::remote_error_code(&error);
                let code = remote.unwrap_or_else(|| match error.kind() {
                    NotFound | NotConnected | ConnectionAborted => "not_connected",
                    Interrupted if !cancel.load(Ordering::Acquire) => "target_changed",
                    Interrupted | TimedOut => "cancelled_or_timeout",
                    Unsupported => "unsupported",
                    PermissionDenied => "access_denied",
                    InvalidInput => "invalid_request",
                    InvalidData => "invalid_reply",
                    _ => "transport_or_input",
                });
                let message = match code {
                    "not_connected" => String::from(
                        "No saved authenticated connection. Connect to a device in Remote Debugger first.",
                    ),
                    "target_changed" => {
                        "The support session changed. Call remote_status again.".into()
                    }
                    "cancelled_or_timeout" => "The operation was cancelled or timed out.".into(),
                    _ => error.to_string(),
                };
                json!({"id":self.id,"ok":false,"targetId":self.target,"machine":self.machine,
                    "data":null,"error":code,"message":message,"rpcOk":remote.map(|_|false),"exitCode":null})
            }
        }
    }
}

fn changed() -> io::Error {
    io::ErrorKind::Interrupted.into()
}

pub(super) fn failure(request: &Value, error: io::Error, cancel: &AtomicBool) -> Value {
    Reply::for_request(request).finish(Err(error), cancel)
}

pub fn connected(request: &Value, root: &Path, cancel: &AtomicBool) -> Option<io::Result<Value>> {
    let operation = request["operation"].as_str()?;
    if !matches!(
        operation,
        "reports" | "status" | "system" | "processes" | "process.info" | "file.info"
    ) {
        return None;
    }
    let mut reply = Reply::for_request(request);
    let result = (|| {
        if !rd_local_api::uuid(reply.id) {
            return Err(invalid("id must be a UUID."));
        }
        if request.get("targetId").is_some_and(|s| !s.is_string()) {
            return Err(invalid("Invalid targetId."));
        }
        let seconds = match request.get("timeoutSeconds") {
            None => 60,
            Some(n) => n
                .as_u64()
                .filter(|n| (1..=300).contains(n))
                .ok_or_else(|| invalid("timeoutSeconds must be between 1 and 300."))?,
        };
        reply.query(parse(operation, request)?, root, seconds, cancel)
    })();
    Some(Ok(reply.finish(result, cancel)))
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "5be6d265-407f-4ecf-8652-15db90ae5ca1";

    #[test]
    fn read_queries_get_one_strictly_typed_argument_and_a_bound_target() {
        assert_eq!(
            parse("reports", &json!({"args":{"id":"wrong key"}}))
                .unwrap_err()
                .to_string(),
            "Unexpected operation argument."
        );
        assert_eq!(
            parse("process.info", &json!({"args":{"pid":42}})).unwrap(),
            Query::Process(42)
        );
        for (op, args) in [
            ("status", json!({"extra":1})),
            ("system", json!({})),
            ("process.info", json!({"pid":-1})),
            ("process.info", json!({"pid":2147483648u64})),
            ("file.info", json!({"path":"\0"})),
            ("reports", json!({"reportId":"..\\other"})),
        ] {
            let request = json!({"id":ID,"operation":op,"args":args});
            let reply = connected(&request, Path::new(""), &AtomicBool::new(false))
                .unwrap()
                .unwrap();
            assert_eq!(reply["error"], "invalid_request");
            assert_eq!(reply["id"], ID);
            assert!(reply["data"].is_null());
        }
        let request = json!({"id":ID,"operation":"status"});
        let reply = connected(&request, Path::new(""), &AtomicBool::new(true))
            .unwrap()
            .unwrap();
        assert_eq!(reply["error"], "cancelled_or_timeout");
        for op in [
            "command",
            "upload",
            "android.touch",
            "local.connect",
            "screenshot",
        ] {
            assert!(
                connected(
                    &json!({"id":ID,"operation":op}),
                    Path::new(""),
                    &AtomicBool::new(false)
                )
                .is_none()
            );
        }
    }

    #[test]
    fn status_distinguishes_permission_from_readiness_and_matching() {
        let mut hb =
            json!({"session":{"connected":true,"state":"connected"},"binaryMatched":false});
        let win = status_data(&hb, &json!({"machine":"Fixture"}), "Fixture");
        assert_eq!(win["ready"], true);
        assert_eq!(win["binaryMatched"], false);
        hb["session"]["ready"] = false.into();
        assert_eq!(status_data(&hb, &Value::Null, "Fixture")["ready"], false);
        hb["platform"] = "android".into();
        hb["session"]["ready"] = true.into();
        let phone = status_data(&hb, &Value::Null, "Phone");
        assert_eq!(
            phone["status"],
            json!({"machine":"Phone","platform":"android"})
        );
        assert_eq!(phone["inputAllowed"], false);
        assert!(phone.get("binaryMatched").is_none());
    }
}
