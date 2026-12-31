//! Local broker envelopes. Only handler arguments cross as JSON. They stay
//! byte-for-byte intact, including property order, duplicate keys and numbers.
use crate::{
    dispatch::{Facts, authorize},
    pipe_io::MAX_FRAME,
};
use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::{fmt, ptr, slice};
use windows_sys::{Win32::System::Com::CoCreateGuid, core::GUID};

const KEEP: u32 = 1;
const LEASE: u32 = 2;
const ERROR: u32 = 4;
const CLOSE: u32 = 8;

#[repr(C)]
pub(super) struct Text {
    ptr: *const u8,
    len: i32,
}

impl Text {
    fn new(s: &str) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len() as i32,
        }
    }
}

#[repr(C)]
pub(super) struct Call {
    pub id: Text,
    pub operation: Text,
    pub args: Text,
    pub seconds: i32,
    pub flags: u32,
    pub slot: i32,
    pub deadline: i32,
}

pub(super) type Exchange = extern "system" fn(&Call, &mut *const u8, &mut u32) -> i32;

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
    // At most three bounded arguments also satisfy the aggregate size limit.
    if !(2..=3).contains(&args.arguments.len()) || args.arguments[0] != "--support-refresh-launch" {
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

fn malformed(length: usize) -> Option<Vec<u8>> {
    let mut g = GUID::default();
    if unsafe { CoCreateGuid(&mut g) } < 0 {
        return None;
    }
    let tail = u64::from_be_bytes(g.data4);
    let id = format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        g.data1,
        g.data2,
        g.data3,
        tail >> 48,
        tail & 0xffff_ffff_ffff
    );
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

/// # Safety
/// The synchronous host lends a pinned result until the next call or pump
/// exit. No callback may retain an input pointer. Zero means the host took
/// over the pipe or closed it and there is no further response to write.
pub(super) unsafe fn respond(
    bytes: &[u8],
    lease: &mut bool,
    facts: Facts,
    exchange: Exchange,
) -> Option<(Vec<u8>, bool)> {
    let Some(req) = decode(bytes) else {
        return Some((malformed(bytes.len())?, false));
    };
    if *lease && let Err(message) = validate_refresh(&req) {
        let reply = Reply {
            id: &req.id,
            ok: false,
            data: None,
            error: Some("maintenance_invalid_request"),
            message: Some(message),
            keep_alive: false,
        };
        return Some((reply.encode()?, true));
    }
    let (slot, deadline, keep) = if *lease {
        (-1, req.seconds, false)
    } else {
        match authorize(&req.operation, req.keep, facts) {
            Ok(plan) => (plan.slot, plan.deadline, plan.keep),
            Err((error, message)) => {
                let reply = Reply {
                    id: &req.id,
                    ok: false,
                    data: None,
                    error: Some(error),
                    message: Some(message),
                    keep_alive: false,
                };
                return Some((reply.encode()?, false));
            }
        }
    };
    let call = Call {
        id: Text::new(&req.id),
        operation: Text::new(&req.operation),
        args: Text::new(req.args.map_or("", RawValue::get)),
        seconds: req.seconds,
        flags: u32::from(keep) | if *lease { LEASE } else { 0 },
        slot,
        deadline,
    };
    let mut result = ptr::null();
    let mut flags = 0;
    let size = exchange(&call, &mut result, &mut flags);
    if result.is_null() || !(1..=MAX_FRAME as i32).contains(&size) || flags & !15 != 0 {
        return None;
    }
    let payload = unsafe { slice::from_raw_parts(result, size as usize) };
    let ok = flags & ERROR == 0;
    // Only the verified host can grant a lease. An existing lease never
    // goes back to normal dispatch, including after a rejected refresh.
    if flags & LEASE != 0 {
        if *lease || !ok || req.operation != "maintenance.open" {
            return None;
        }
        *lease = true;
    }
    let keep = flags & KEEP != 0 && keep && !*lease;
    let [error, message] = if ok {
        [None, None]
    } else {
        serde_json::from_slice::<[Option<String>; 2]>(payload).ok()?
    };
    let reply = Reply {
        id: &req.id,
        ok,
        data: if ok {
            Some(serde_json::from_slice::<&RawValue>(payload).ok()?)
        } else {
            None
        },
        error: error.as_deref(),
        message: message.as_deref(),
        keep_alive: keep,
    };
    Some((reply.encode()?, flags & CLOSE == 0 && (*lease || keep)))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        extern "system" fn retired(_: i32) -> i32 {
            64
        }
        extern "system" fn reject(_: &Call, out: &mut *const u8, flags: &mut u32) -> i32 {
            let body = br#"["maintenance_invalid_request","unavailable"]"#;
            *out = body.as_ptr();
            *flags = ERROR;
            body.len() as i32
        }
        let mut lease = false;
        let (body, more) = unsafe {
            respond(
                br#"{"id":"blocked","operation":"update.status"}"#,
                &mut lease,
                retired,
                reject,
            )
        }
        .unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"], "broker_identity_rejected");
        assert!(!more && !lease);
        lease = true;
        let (body, more) = unsafe {
            respond(
                br#"{"id":"original","operation":"other"}"#,
                &mut lease,
                retired,
                reject,
            )
        }
        .unwrap();
        assert!(lease && more);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"id":"original","ok":false,"data":null,"error":"maintenance_invalid_request",
                "message":"Only bounded explicit maintenance commands are accepted.","keepAlive":false})
        );
        for (arguments, timeout, allowed) in [
            (r#"["--support-refresh-launch","signal"]"#, 1, true),
            (
                r#"["--support-refresh-launch","signal","transaction"]"#,
                300,
                true,
            ),
            (r#"["--support-refresh-launch","signal"]"#, 301, false),
            (r#"["--support-refresh-launch"]"#, 30, false),
            (r#"["--other","signal"]"#, 30, false),
            (r#"["--support-refresh-launch","a","b","c"]"#, 30, false),
        ] {
            let frame = format!(
                r#"{{"id":"id","operation":"maintenance.command","timeoutSeconds":{timeout},"args":{{"file":"app","arguments":{arguments}}}}}"#
            );
            let (body, more) =
                unsafe { respond(frame.as_bytes(), &mut lease, retired, reject) }.unwrap();
            let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(reply["message"] == "unavailable", allowed);
            assert!(more && lease);
        }
        let (body, more) = unsafe { respond(&[], &mut lease, retired, reject) }.unwrap();
        assert!(!more);
        let err: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(err["error"], "broker_invalid_request");
        assert_eq!(err["id"].as_str().unwrap().len(), 36);
    }
}
