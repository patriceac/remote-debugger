//! Bounded local broker envelopes. Only a verified connection can acquire a
//! lease and its next frame never returns to ordinary dispatch.
use crate::{
    dispatch::{Access, Job, authorize},
    pipe_io::MAX_FRAME,
};
use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, Visitor},
};
use serde_json::Value;
use serde_json::value::RawValue;
use std::{fmt, io};
use windows_sys::{Win32::System::Com::CoCreateGuid, core::GUID};

struct Request<'a> {
    id: String,
    operation: String,
    args: Option<&'a RawValue>,
    seconds: i32,
    keep: bool,
}

// JsonSerializerDefaults.Web also accepts quoted integer fields.
#[derive(Deserialize)]
#[serde(untagged)]
enum Integer {
    Number(i64),
    Quoted(String),
}

impl Integer {
    fn read<E: de::Error>(self) -> Result<i64, E> {
        match self {
            Self::Number(n) => Ok(n),
            Self::Quoted(s) => s.parse().map_err(E::custom),
        }
    }
}

struct Envelope;
impl<'a> Visitor<'a> for Envelope {
    type Value = Request<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a broker request")
    }
    fn visit_map<M: MapAccess<'a>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let (mut id, mut operation, mut args) = (None, None, None);
        let mut seconds = 60;
        let mut keep = false;
        while let Some(mut key) = map.next_key::<String>()? {
            // Only envelope keys are case insensitive. The operation must
            // match the signed host's handler table exactly.
            key.make_ascii_lowercase();
            match key.as_str() {
                "id" => id = map.next_value::<Option<String>>()?,
                "operation" => operation = map.next_value::<Option<String>>()?,
                "args" => args = Some(map.next_value::<&RawValue>()?),
                "timeoutseconds" => {
                    seconds = i32::try_from(map.next_value::<Integer>()?.read::<M::Error>()?)
                        .map_err(de::Error::custom)?
                }
                "keepalive" => keep = map.next_value()?,
                "token" | "binarysha256" => {
                    map.next_value::<Option<String>>()?;
                }
                "signindesktop" => {
                    map.next_value::<bool>()?;
                }
                "desktopgeneration" => {
                    map.next_value::<Integer>()?.read::<M::Error>()?;
                }
                _ => {
                    map.next_value::<de::IgnoredAny>()?;
                }
            }
        }
        Ok(Request {
            id: id.ok_or_else(|| de::Error::missing_field("id"))?,
            operation: operation.unwrap_or_default(),
            args,
            seconds,
            keep,
        })
    }
}

fn decode(bytes: &[u8]) -> Option<Request<'_>> {
    use serde::Deserializer;
    if !(1..=MAX_FRAME).contains(&bytes.len()) {
        return None;
    }
    // RawValue skips nested values. Retain the host's 64-level limit even
    // for unknown properties, without reserializing the arguments.
    let (mut quoted, mut escaped, mut depth) = (false, false, 0u32);
    for &b in bytes {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'{' | b'[' if !quoted => {
                depth += 1;
                if depth > 64 {
                    return None;
                }
            }
            b'}' | b']' if !quoted => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let req = json.deserialize_map(Envelope).ok()?;
    json.end().ok()?;
    Some(req)
}

// A maintenance connection never returns to ordinary dispatch. Limit callbacks
// to the fixed refresh protocol. The signed host checks the GUID and registered
// application path before it starts a job under the current console lease.
fn validate_refresh(req: &Request<'_>) -> Result<(), &'static str> {
    const BOUNDS: &str = "Only bounded explicit maintenance commands are accepted.";
    const PURPOSE: &str = "Only a Remote Debugger service refresh is allowed.";
    #[derive(Deserialize)]
    struct Refresh {
        file: String,
        arguments: Vec<String>,
    }

    if req.operation != "maintenance.command" || !(1..=300).contains(&req.seconds) {
        return Err(BOUNDS);
    }
    let args: Refresh = serde_json::from_str(req.args.ok_or(BOUNDS)?.get()).map_err(|_| BOUNDS)?;
    if args.file.trim().is_empty()
        || args.file.encode_utf16().count() > 32767
        || args
            .arguments
            .iter()
            .any(|a| a.encode_utf16().count() > 32767)
    {
        return Err(BOUNDS);
    }
    // Local refresh only. This build cannot accept a remote transaction.
    if args.arguments.len() != 2 || args.arguments[0] != "--support-refresh-launch" {
        return Err(PURPOSE);
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Reply<'a> {
    id: &'a str,
    ok: bool,
    data: Option<&'a RawValue>,
    error: Option<&'a str>,
    message: Option<&'a str>,
    keep_alive: bool,
}

impl Reply<'_> {
    fn encode(self) -> Option<Vec<u8>> {
        let bytes = serde_json::to_vec(&self).ok()?;
        (bytes.len() <= MAX_FRAME).then_some(bytes)
    }
}

pub(super) fn uuid() -> Option<String> {
    let mut g = GUID::default();
    if unsafe { CoCreateGuid(&mut g) } < 0 {
        return None;
    }
    let tail = u64::from_be_bytes(g.data4);
    Some(format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        g.data1,
        g.data2,
        g.data3,
        tail >> 48,
        tail & 0xffff_ffff_ffff
    ))
}

fn malformed(length: usize) -> Option<Vec<u8>> {
    let id = uuid()?;
    Reply {
        id: &id,
        ok: false,
        data: None,
        error: Some("broker_invalid_request"),
        message: Some(if length == 0 {
            "Invalid frame length."
        } else {
            "Invalid broker request."
        }),
        keep_alive: false,
    }
    .encode()
}

fn valid_id(id: &str) -> bool {
    rd_update_job::journal::guid(id)
        || (id.len() == 36
            && id.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            }))
}

pub(super) fn respond(
    bytes: &[u8],
    lease: &mut bool,
    access: Access,
    exchange: impl FnOnce(Job, &Value, u32) -> io::Result<Value>,
) -> Option<(Vec<u8>, bool)> {
    let Some(req) = decode(bytes) else {
        return Some((malformed(bytes.len())?, false));
    };
    let reject = |error, message, more| {
        let reply = Reply {
            id: &req.id,
            ok: false,
            data: None,
            error: Some(error),
            message: Some(message),
            keep_alive: false,
        };
        Some((reply.encode()?, more))
    };
    if !valid_id(&req.id) {
        return reject(
            if *lease {
                "maintenance_invalid_request"
            } else {
                "broker_invalid_request"
            },
            "Broker request id must be a UUID.",
            *lease,
        );
    }
    let (job, deadline, keep) = if *lease {
        if access != Access::Desktop {
            return reject(
                "broker_identity_rejected",
                "The registered desktop is required.",
                false,
            );
        }
        if let Err(message) = validate_refresh(&req) {
            return reject("maintenance_invalid_request", message, true);
        }
        (Job::MaintenanceRefresh, req.seconds, false)
    } else {
        match authorize(&req.operation, req.keep, access) {
            Ok(plan) => (plan.job, plan.deadline, plan.keep),
            Err((error, message)) => return reject(error, message, false),
        }
    };
    let args = match req.args {
        Some(raw) => serde_json::from_str(raw.get()).ok()?,
        None => Value::Null,
    };
    let data = match exchange(job, &args, deadline as u32) {
        Ok(value) => value,
        Err(error) => {
            let (code, message) = match (*lease, error.kind()) {
                (true, io::ErrorKind::PermissionDenied) => (
                    "administrator_required",
                    "An active console administrator is required.",
                ),
                (true, io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData) => (
                    "maintenance_invalid_request",
                    "Only a Remote Debugger service refresh is allowed.",
                ),
                (true, io::ErrorKind::Interrupted | io::ErrorKind::TimedOut) => (
                    "maintenance_cancelled",
                    "The service refresh was cancelled or reached its deadline.",
                ),
                (true, _) => ("maintenance_failed", "The service refresh failed."),
                (_, io::ErrorKind::PermissionDenied) => (
                    "broker_identity_rejected",
                    "The registered application is not authorized for this operation.",
                ),
                (_, io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput) => {
                    ("broker_invalid_request", "Invalid broker request.")
                }
                (_, io::ErrorKind::Unsupported) => (
                    "broker_invalid_request",
                    "Unsupported privileged broker operation.",
                ),
                (_, io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => (
                    "broker_cancelled",
                    "The broker operation was cancelled or timed out.",
                ),
                _ => (
                    "broker_failed",
                    "The support service could not complete this request.",
                ),
            };
            return reject(code, message, *lease);
        }
    };
    if job == Job::MaintenanceOpen {
        *lease = true;
    }
    let keep = keep && !*lease;
    let payload = serde_json::value::to_raw_value(&data).ok()?;
    let reply = Reply {
        id: &req.id,
        ok: true,
        data: Some(&payload),
        error: None,
        message: None,
        keep_alive: keep,
    };
    Some((reply.encode()?, *lease || keep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_status_is_one_read_only_frame_and_does_not_open_a_lease() {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/platform-status.json")).unwrap();
        let request = serde_json::to_vec(&fixture["request"]).unwrap();
        let mut lease = false;
        let (reply, more) = respond(
            &request,
            &mut lease,
            Access::Desktop,
            |job, args, deadline| {
                assert_eq!(job, Job::PlatformStatus);
                assert_eq!(args, &serde_json::json!({}));
                assert_eq!(deadline, 60);
                Ok(fixture["reply"]["data"].clone())
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&reply).unwrap(),
            fixture["reply"]
        );
        assert!(!more && !lease);
        let (denied, more) = respond(&request, &mut lease, Access::Rejected, |_, _, _| {
            panic!("unregistered worker")
        })
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&denied).unwrap()["error"],
            "broker_identity_rejected"
        );
        assert!(!more && !lease);
    }

    #[test]
    fn web_envelope_preserves_the_original_handler_arguments() {
        let req = decode(br#"{"ID":"A","Operation":"update.status","timeoutSeconds":"35","KeepAlive":true,
            "desktopGeneration":"9223372036854775807","extra":[],"args":{"x":1,"x":2,"X":1.000e-40}}"#).unwrap();
        assert_eq!(req.id, "A");
        assert_eq!(req.operation, "update.status");
        assert!(req.keep);
        assert_eq!(req.seconds, 35);
        assert_eq!(req.args.unwrap().get(), r#"{"x":1,"x":2,"X":1.000e-40}"#);
        assert_eq!(decode(br#"{"id":"a"}"#).unwrap().seconds, 60);
        for bad in [
            r#"{"id":"a","keepAlive":1}"#,
            r#"{"id":"a","token":true}"#,
            r#"{"id":"a","timeoutSeconds":2147483648}"#,
            r#"{"id":"a"}{}"#,
        ] {
            assert!(decode(bad.as_bytes()).is_none());
        }
        let deep = format!(
            r#"{{"id":"a","args":{}{}}}"#,
            "[".repeat(64),
            "]".repeat(64)
        );
        assert!(decode(deep.as_bytes()).is_none());
    }

    #[test]
    fn malformed_frames_close_and_rejected_refreshes_stay_restricted() {
        const ID: &str = "0123456789abcdef0123456789abcdef";
        let mut lease = false;
        let send = |op: &str, lease: &mut bool| {
            let frame = serde_json::json!({"id":ID,"operation":op}).to_string();
            let access = if *lease {
                Access::Desktop
            } else {
                Access::Rejected
            };
            let (body, more) =
                respond(frame.as_bytes(), lease, access, |_, _, _| panic!()).unwrap();
            (serde_json::from_slice::<Value>(&body).unwrap(), more)
        };
        let (reply, more) = send("update.status", &mut lease);
        assert_eq!(reply["error"], "broker_identity_rejected");
        assert!(!more && !lease);
        lease = true;
        let (reply, more) = send("other", &mut lease);
        assert!(lease && more);
        assert_eq!(reply["error"], "maintenance_invalid_request");
        assert_eq!(reply["id"], ID);
        for (arguments, timeout, allowed) in [
            (r#"["--support-refresh-launch","signal"]"#, 1, true),
            (
                r#"["--support-refresh-launch","signal","transaction"]"#,
                300,
                false,
            ),
            (r#"["--support-refresh-launch","signal"]"#, 301, false),
            (r#"["--support-refresh-launch"]"#, 30, false),
            (r#"["--other","signal"]"#, 30, false),
            (r#"["--support-refresh-launch","a","b","c"]"#, 30, false),
        ] {
            let frame = format!(
                r#"{{"id":"{ID}","operation":"maintenance.command","timeoutSeconds":{timeout},"args":{{"file":"app","arguments":{arguments}}}}}"#
            );
            let (body, more) = respond(
                frame.as_bytes(),
                &mut lease,
                Access::Desktop,
                |job, _, _| {
                    assert_eq!(job, Job::MaintenanceRefresh);
                    Ok(Value::Null)
                },
            )
            .unwrap();
            let reply: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(reply["ok"], allowed);
            assert!(more && lease);
        }
        let (body, more) = respond(&[], &mut lease, Access::Desktop, |_, _, _| panic!()).unwrap();
        assert!(!more);
        let err: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(err["error"], "broker_invalid_request");
        assert_eq!(err["id"].as_str().unwrap().len(), 36);
    }
}
