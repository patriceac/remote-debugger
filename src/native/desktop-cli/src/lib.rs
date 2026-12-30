//! Read-only operations of the desktop CLI. Unknown verbs are left to the
//! existing signed client before reading input or contacting a device.
use rd_controller::{Controller, Peer};
use serde_json::{Value, json};
use std::{io, path::Path, sync::atomic::AtomicBool};

mod attached;
mod reports;
pub use reports::recent_errors;

pub fn connected(request: &Value, root: &Path, cancel: &AtomicBool) -> Option<io::Result<Value>> {
    attached::connected(request, root, cancel)
}

fn discovery(peers: Vec<Peer>, fallback: bool) -> Value {
    let rows = peers
        .into_iter()
        .filter(|p| p.online && !p.host.is_empty())
        .map(|p| {
            json!({
                "name":p.name,"host":p.host,"port":p.port,"fingerprint":p.fingerprint,
                "supportId":p.support_id, "platform":p.platform
            })
        })
        .collect::<Vec<_>>();
    json!({"ok":true,"peers":rows,"usedLanFallback":fallback})
}

// Never infer readiness from local files. When both components are present
// (or their state is uncertain), leave the authenticated broker exchange to
// the registered signed application.
fn unprovisioned(install: &Path, state: &Path) -> Option<Value> {
    if install
        .join("RemoteDebugger.Support.exe")
        .try_exists()
        .ok()?
        && state.join("platform.json").try_exists().ok()?
    {
        return None;
    }
    Some(json!({
        "ok":true,"receipt":state.join("provisioning-receipt.json"),
        "status":{"availability":"NotProvisioned","provisioned":false,"available":false,
            "identityVerified":false,"firewallReady":false,"requiresAdministratorConsent":true,
            "message":"Privileged local support is not provisioned. The first setup requires one explicit Windows administrator consent.",
            "registeredApplicationPath":null,"publisherThumbprint":null,"serviceVersion":null,
            "interactiveInputAvailable":false}
    }))
}

fn query(verb: &str, root: &Path) -> io::Result<(Value, i32)> {
    match verb {
        "device-id" => {
            let fingerprint = rd_controller::device_fingerprint(root).map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    io::Error::other("Start the receiver to create this device's identity.")
                } else {
                    e
                }
            })?;
            Ok((
                json!({"name":rd_local_api::machine_name()?,"fingerprint":fingerprint}),
                0,
            ))
        }
        "admin-status" => {
            let is_admin = rd_controller::is_admin(root);
            Ok((json!({"ok":true,"isAdmin":is_admin}), i32::from(!is_admin)))
        }
        "auto-wan" => Ok((
            json!({"ok":true,"enabled":!root.join("automatic-wan.disabled").is_file()}),
            0,
        )),
        "discover" => {
            let (peers, fallback) = Controller::open(root)?.discover_presence_with_fallback()?;
            Ok((discovery(peers, fallback), 0))
        }
        "updater-status" => Ok((rd_update_ui::updater_status(&Controller::open(root)?)?, 0)),
        _ => unreachable!(),
    }
}

/// Pass the complete command line without argv[0]. A recognized verb never
/// falls through to another implementation, including on transport failure.
pub fn run(args: &[String], root: &Path) -> Option<i32> {
    if !args.first()?.eq_ignore_ascii_case("cli") {
        return None;
    }
    let verb = args.get(1).map(String::as_str).unwrap_or("help");
    match (verb, args.len()) {
        ("help", 1 | 2) => {
            print!("{}", include_str!("help.txt"));
            return Some(0);
        }
        ("check-video", 2) => {
            return Some(match rd_video::check_runtime() {
                Ok(()) => 0,
                Err(e) => {
                    println!("{e}");
                    1
                }
            });
        }
        ("platform-status", 2) => {
            let (install, state) = rd_local_api::support_paths().ok()?;
            let result = unprovisioned(&install, &state)?;
            println!("{result}");
            return Some(0);
        }
        ("auto-wan", 3) if args[2] == "status" => {}
        ("device-id" | "admin-status" | "discover" | "updater-status", 2) => {}
        _ => return None,
    }
    let (result, exit) = query(verb, root).unwrap_or_else(|e| {
        let error = match e.kind() {
            io::ErrorKind::PermissionDenied => "access_denied",
            io::ErrorKind::Interrupted => "cancelled",
            _ => "transport_or_input",
        };
        (json!({"ok":false,"error":error,"message":e.to_string()}), 2)
    });
    println!("{result}");
    Some(exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_exposes_only_online_approved_endpoints_and_public_peer_fields() {
        let endpoint = Peer {
            name: "Fixture".into(),
            host: "192.0.2.1".into(),
            port: 45832,
            fingerprint: "A".repeat(64),
            support_id: "RD-1234-1234-1234-1234".into(),
            platform: "windows".into(),
            signed_in_user: "not-printed".into(),
            online: true,
            ..Default::default()
        };
        let found = discovery(
            vec![
                Peer::default(),
                Peer {
                    online: false,
                    ..endpoint.clone()
                },
                endpoint,
            ],
            true,
        );
        assert_eq!(found["peers"].as_array().unwrap().len(), 1);
        assert_eq!(found["peers"][0].as_object().unwrap().len(), 6);
        assert!(found["peers"][0].get("signedInUser").is_none());
        assert_eq!(found["usedLanFallback"], true);
    }

    #[test]
    fn mutating_nondefault_and_unrecognized_verbs_are_left_untouched() {
        for line in [
            "cli device-id --new",
            "cli admin-status --data-root X",
            "cli updater-status --data-root X",
            "cli updater-status --check",
            "cli auto-wan off",
            "cli connected --request -",
            "cli platform-provision",
            "cli call --request -",
            "--receiver",
        ] {
            let args = line
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert_eq!(run(&args, Path::new("")), None);
        }
    }
}
