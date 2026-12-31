//! Session restore decisions. The protected store, fixed-time pin comparison
//! and grant stay with the caller. Only a successful heartbeat commits a grant.
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum Command {
    Read {
        relay: bool,
        fingerprint: Option<String>,
    },
    Grant {
        pin: bool,
        token_valid: bool,
        leased: bool,
        android: bool,
        same_host: bool,
        direct: bool,
        saved_lan: bool,
        port: i32,
    },
    Heartbeat {
        ok: bool,
        error: Option<String>,
        data: Value,
    },
    Prefer {
        relay: bool,
        lan: bool,
        after_update: bool,
        restoring: bool,
        sign_in: bool,
    },
}

pub(super) fn step(bytes: &[u8]) -> Option<Value> {
    use Command::*;
    Some(match serde_json::from_slice(bytes).ok()? {
        Read { relay, fingerprint } => {
            json!(relay && fingerprint.as_deref().is_some_and(super::hash))
        }
        Grant {
            pin,
            token_valid,
            leased,
            android,
            same_host,
            direct,
            saved_lan,
            port,
        } => {
            // Restarted Android receivers issue a fresh invitation and an empty grant.
            if !pin || !token_valid || leased || (android && !same_host) {
                Value::Null
            } else {
                json!({"seconds":10, "savedLan":!direct && saved_lan && (1..=65535).contains(&port)})
            }
        }
        Heartbeat { ok, error, data } => {
            if error.as_deref() == Some("access_denied") {
                Value::Bool(false)
            } else if !ok {
                Value::Null // The transport must propagate the original operation error.
            } else {
                Value::Bool(data["session"]["connected"] == true)
            }
        }
        Prefer {
            relay,
            lan,
            after_update,
            restoring,
            sign_in,
        } => {
            if !relay || lan || (after_update && (!restoring || sign_in)) {
                Value::Null
            } else {
                json!({"seconds":if after_update {4} else {15}, "includeWan":!after_update})
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn plan(cmd: &Value) -> Value {
        step(cmd.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn pinned_grants_respect_invitations_leases_and_live_heartbeat() {
        assert_eq!(
            plan(&json!({"op":"read","relay":true,"fingerprint":"A".repeat(64)})),
            true
        );
        let mut grant = json!({"op":"grant","pin":true,"tokenValid":true,"leased":false,
            "android":true,"sameHost":false,"direct":false,"savedLan":true,"port":45832});
        assert!(plan(&grant).is_null());
        grant["sameHost"] = json!(true);
        assert_eq!(plan(&grant), json!({"seconds":10,"savedLan":true}));
        grant["leased"] = json!(true);
        assert!(plan(&grant).is_null());
        let mut heartbeat =
            json!({"op":"heartbeat","ok":false,"data":null,"error":"access_denied"});
        assert_eq!(plan(&heartbeat), false);
        heartbeat["error"] = json!("session_changed");
        assert!(plan(&heartbeat).is_null());
        heartbeat = json!({"op":"heartbeat","ok":true,"data":{"session":{"connected":true}}});
        assert_eq!(plan(&heartbeat), true);
        heartbeat["data"]["session"]["connected"] = json!(false);
        assert_eq!(plan(&heartbeat), false);
        let mut restore = json!({"op":"prefer","relay":true,"lan":false,"afterUpdate":true,"restoring":true,"signIn":true});
        assert!(plan(&restore).is_null());
        restore["signIn"] = json!(false);
        assert_eq!(plan(&restore), json!({"seconds":4,"includeWan":false}));
    }
}
