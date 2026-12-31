//! Windows CLI workflows. Only the host owns protected credentials, the
//! authenticated broker and managed peer transports.
use rd_controller::{Controller, WakeSettings};
use serde_json::{Value, json};
use std::io;

type Invoke<'a> = dyn Fn(&Value) -> io::Result<Value> + 'a;

fn text<'a>(v: &'a Value, key: &str) -> io::Result<&'a str> {
    v[key]
        .as_str()
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn check_local(invoke: &Invoke<'_>) -> io::Result<Value> {
    // Always use the local enrolled identity, never an input path or peer.
    let enrollment = invoke(&json!({"action":"localEnrollment"}))?;
    let fingerprint = text(&enrollment, "fingerprint")?;
    let updater = text(&enrollment, "updater")?;
    let rows = invoke(&json!({"action":"updaterStatus"}))?;
    if fingerprint.is_empty()
        || updater.is_empty()
        || !rows.as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["fingerprint"] == fingerprint && r["updater"] == updater)
        })
    {
        return Err(io::Error::other("No matching local updater."));
    }
    let data = invoke(&json!({"action":"checkNow","fingerprint":fingerprint,"updater":updater}))?;
    Ok(json!({"ok":true,"data":data}))
}

fn pair(job: &Value, invoke: &Invoke<'_>, cancelled: &dyn Fn() -> bool) -> io::Result<Value> {
    let host = text(job, "host")?;
    let fingerprint = text(job, "fingerprint")?;
    let pin = fingerprint.replace(':', "").to_ascii_uppercase();
    if !fingerprint.is_empty() && pin.len() != 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "When supplied, --fingerprint must be a SHA-256 certificate fingerprint.",
        ));
    }
    let nearby = invoke(&json!({"action":"nearby","milliseconds":1500}))?;
    let discovered = nearby["peers"]
        .as_array()
        .ok_or(io::ErrorKind::InvalidData)?
        .iter()
        .find(|peer| {
            ["host", "supportId"].iter().any(|field| {
                peer[*field]
                    .as_str()
                    .is_some_and(|v| v.eq_ignore_ascii_case(host))
            })
        });
    let fallback;
    let (peer, expected) = match discovered {
        Some(peer) => (peer, pin.as_str()),
        None => {
            let is_id = host
                .trim()
                .get(..3)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("RD-"));
            let id = job["supportId"]
                .as_str()
                .unwrap_or(if is_id { host } else { "" });
            fallback = json!({"name":host,"host":host,"port":job["port"],
                "fingerprint":fingerprint,"supportId":id,"platform":""});
            (&fallback, "")
        }
    };
    if nearby["private"] == true && text(peer, "supportId")?.is_empty() {
        return Err(io::Error::other(
            text(&nearby, "privateLanError")?.to_owned(),
        ));
    }
    // The host checks a discovered pin in constant time before reading input.
    // The pairing code, key and resulting connection token never cross the ABI.
    let relay = invoke(&json!({"action":"pair","peer":peer,"pin":expected}))?;
    if relay == true
        && let Err(error) = invoke(&json!({"action":"preferDirect"}))
        && cancelled()
    {
        return Err(error);
    }
    let connection = invoke(&json!({"action":"saveConnection"}))?;
    Ok(json!({"ok":true,"paired":true,"connection":connection}))
}

pub(super) fn run(
    job: &Value,
    invoke: &Invoke<'_>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(i32, String)> {
    let call = |request: &Value| {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        invoke(request)
    };
    let operation = text(job, "operation")?;
    let reply = match operation {
        "CheckLocal" => check_local(&call)?,
        "Reactivate" => {
            call(&json!({"action":"reactivate"}))?;
            let identity = call(&json!({"action":"identity"}))?;
            if !identity["fingerprint"].is_string() {
                return Err(io::Error::other(
                    "Start the receiver to create this device's identity.",
                ));
            }
            identity
        }
        "Approve" => {
            let device =
                json!({"fingerprint":job["fingerprint"],"name":job["name"],"platform":"windows"});
            call(&json!({"action":"approve","device":device}))?;
            json!({"ok":true,"device":device})
        }
        "Wake" => {
            let profile = call(&json!({"action":"authorizeWake"}))?;
            let data = if let Some(root) = profile.as_str() {
                let port = job["port"]
                    .as_u64()
                    .and_then(|v| u16::try_from(v).ok())
                    .ok_or(io::ErrorKind::InvalidInput)?;
                let settings = WakeSettings::new(text(job, "mac")?, text(job, "address")?, port)?;
                Controller::open(root)?.send_cli_wake(settings)?
            } else if profile.is_null() {
                // LAN-only profiles use the existing Windows adapter selection.
                call(&json!({"action":"sendLanWake"}))?
            } else {
                return Err(io::ErrorKind::InvalidData.into());
            };
            json!({"ok":true,"data":data})
        }
        "AdminImport" => {
            call(&json!({"action":"stageAdmin"}))?;
            json!({"ok":true,"staged":true})
        }
        "AdminDisable" => {
            let changed = call(&json!({"action":"disableAdmin"}))?;
            json!({"ok":true,"isAdmin":false,"changed":changed})
        }
        "NetworkProfile" => {
            let profile = call(&json!({"action":"signProfile"}))?;
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            std::fs::write(text(job, "file")?, serde_json::to_vec(&profile)?)?;
            json!({"ok":true})
        }
        "InternetImport" => {
            call(&json!({"action":"importProfile"}))?;
            json!({"ok":true,"configured":true})
        }
        "PlatformStatus" | "Provision" => {
            let provision = operation == "Provision";
            let mut result = call(&json!({"action":if provision {"provision"} else {"status"}}))?;
            let ready = result["status"]["provisioned"]
                .as_bool()
                .ok_or(io::ErrorKind::InvalidData)?;
            result["ok"] = json!(!provision || ready);
            result
        }
        "LanDiscovery" => {
            let found = call(&json!({"action":"discover","milliseconds":2500}))?;
            json!({"ok":true,"peers":found["peers"],"usedLanFallback":found["usedLanFallback"]})
        }
        "Pair" => pair(job, &call, cancelled)?,
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    Ok((i32::from(reply["ok"] == false), format!("{reply}\r\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_check_requires_a_single_matching_enrollment() {
        let reply = check_local(&|request| {
            Ok(match request["action"].as_str().unwrap() {
                "localEnrollment" => json!({"fingerprint":"device","updater":"local"}),
                "updaterStatus" => json!([{"fingerprint":"device","updater":"other"},
                {"fingerprint":"other","updater":"local"}]),
                _ => panic!("must not issue a check"),
            })
        });
        assert!(reply.is_err());
    }

    #[test]
    fn pairing_keeps_discovered_pin_and_never_retries_the_handshake() {
        let pin = "AD".repeat(32);
        let job = json!({"operation":"Pair","host":"rd-test","fingerprint":pin.to_lowercase()});
        let steps = std::cell::RefCell::new(
            ["nearby", "pair", "preferDirect", "saveConnection"].into_iter(),
        );
        let nearby = json!({"private":true,"peers":[
            {"host":"192.0.2.1","supportId":"RD-test","fingerprint":pin}
        ]});
        let invoke = |request: &Value| {
            let action = request["action"].as_str().unwrap();
            assert_eq!(steps.borrow_mut().next(), Some(action));
            Ok(match action {
                "nearby" => nearby.clone(),
                "pair" => {
                    assert_eq!(request["pin"], pin);
                    assert_eq!(request["peer"]["host"], "192.0.2.1");
                    json!(true)
                }
                "preferDirect" => return Err(io::ErrorKind::TimedOut.into()),
                "saveConnection" => json!("saved"),
                _ => unreachable!(),
            })
        };
        let (_, reply) = run(&job, &invoke, &|| false).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&reply).unwrap()["connection"],
            "saved"
        );
    }

    #[test]
    fn provision_reports_missing_service_as_operation_failure_only_on_apply() {
        for (operation, expected) in [("Provision", 1), ("PlatformStatus", 0)] {
            let (exit, _) = run(
                &json!({"operation":operation}),
                &|_| Ok(json!({"status":{"provisioned":false},"receipt":"local"})),
                &|| false,
            )
            .unwrap();
            assert_eq!(exit, expected);
        }
    }
}
