use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io;

pub const LIMIT: usize = 4 * 1024 * 1024;
pub const INVALID: &str = "Invalid local client command.";

pub fn malformed(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

pub fn identifier() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("Cannot generate request ID."))?;
    bytes[6] = (bytes[6] & 15) | 0x40;
    bytes[8] = (bytes[8] & 63) | 0x80;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

pub fn device_id(desktop: &str, platform: &str, fingerprint: &str, support_id: &str) -> String {
    let fingerprint = fingerprint.to_ascii_uppercase();
    format!(
        "{:X}",
        Sha256::digest(format!("{desktop}:{platform}:{fingerprint}:{support_id}"))
    )
}

pub fn controller_id(desktop: &str, generation: i64, healthy: bool) -> String {
    let healthy = if healthy { "True" } else { "False" };
    format!(
        "{:X}",
        Sha256::digest(format!("{desktop}:controller:{generation}:{healthy}"))
    )
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|c| c.is_ascii_hexdigit())
}

pub fn uuid(s: &str) -> bool {
    hex(s, 32)
        || (s.len() == 36
            && s.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            }))
}

pub fn local_id(s: &str) -> bool {
    s.strip_prefix("local-").is_some_and(|id| hex(id, 32))
}

pub fn remote_id(s: &str) -> bool {
    s.split_once('.')
        .is_some_and(|(client, session)| hex(client, 64) && hex(session, 64))
}

fn unspecified() -> i32 {
    -1
}

/// Wire-compatible with the desktop's LocalCommand. Check both the CLI's
/// nested arguments and the flattened command received on the local pipe.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Command {
    pub id: String,
    pub operation: String,
    pub target_id: String,
    pub timeout_seconds: u32,
    #[serde(default)]
    pub view: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub frame_id: String,
    #[serde(default = "unspecified")]
    pub x: i32,
    #[serde(default = "unspecified")]
    pub y: i32,
    #[serde(default)]
    pub key: String,
}

impl Command {
    pub(crate) fn from_request(request: &Value) -> io::Result<Self> {
        let fields: &[&str] = match request["operation"].as_str().unwrap_or("") {
            "local.status" | "local.devices" => &[],
            "local.view" => &["view"],
            "local.connect" => &["deviceId"],
            "local.end_support" => &["role", "sessionId"],
            "local.viewer_frame" => &["sessionId"],
            "local.viewer_click" => &["sessionId", "frameId", "x", "y"],
            "local.viewer_key" => &["sessionId", "frameId", "key"],
            _ => return Err(malformed(INVALID)),
        };
        let mut command = json!({
            "id": request["id"],
            "operation": request["operation"],
            "targetId": request.get("targetId").cloned().unwrap_or_else(|| "".into()),
            "timeoutSeconds": request["timeoutSeconds"],
        });
        if let Some(args) = request.get("args") {
            for (name, value) in args.as_object().ok_or_else(|| malformed(INVALID))? {
                if !fields.contains(&name.as_str()) {
                    return Err(malformed("Unexpected operation argument."));
                }
                command[name] = value.clone();
            }
        }
        let result: Self = serde_json::from_value(command).map_err(|_| malformed(INVALID))?;
        result.validate()?;
        Ok(result)
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        let op = self.operation.as_str();
        let actionless = self.view.is_empty() && self.role.is_empty() && self.session_id.is_empty();
        let viewer = self.view.is_empty() && self.role.is_empty() && hex(&self.session_id, 64);
        let frame = viewer && hex(&self.frame_id, 32);
        let operation_ok = match op {
            "local.status" | "local.devices" => actionless,
            "local.connect" => {
                actionless
                    && hex(&self.device_id, 64)
                    && self.device_id.bytes().all(|b| !b.is_ascii_lowercase())
            }
            "local.view" => {
                self.role.is_empty()
                    && self.session_id.is_empty()
                    && matches!(
                        self.view.as_str(),
                        "restore" | "tray" | "give_control" | "take_control"
                    )
            }
            "local.end_support" => {
                self.view.is_empty()
                    && hex(&self.session_id, 64)
                    && matches!(self.role.as_str(), "receiver" | "controller")
            }
            "local.viewer_frame" => viewer,
            "local.viewer_click" => frame && self.x >= 0 && self.y >= 0 && self.key.is_empty(),
            "local.viewer_key" => {
                frame
                    && self.x == -1
                    && self.y == -1
                    && (matches!(
                        self.key.as_str(),
                        "enter"
                            | "escape"
                            | "tab"
                            | "space"
                            | "backspace"
                            | "left"
                            | "up"
                            | "right"
                            | "down"
                    ) || self.key.len() == 1 && self.key.as_bytes()[0].is_ascii_digit())
            }
            _ => false,
        };
        let target_ok = if op == "local.status" {
            self.target_id.is_empty()
        } else {
            local_id(&self.target_id)
        };
        if !uuid(&self.id)
            || !(1..=300).contains(&self.timeout_seconds)
            || !operation_ok
            || !target_ok
            || (op != "local.connect" && !self.device_id.is_empty())
            || (!matches!(op, "local.viewer_key" | "local.viewer_click")
                && (!self.frame_id.is_empty()
                    || self.x != -1
                    || self.y != -1
                    || !self.key.is_empty()))
        {
            return Err(malformed(INVALID));
        }
        Ok(())
    }
}

pub fn failure(id: &str, target: &str, code: &str, message: &str) -> Value {
    json!({
        "id": id, "ok": false, "targetId": (!target.is_empty()).then_some(target),
        "machine": null, "data": null, "error": code, "message": message,
        "rpcOk": null, "exitCode": null,
    })
}
