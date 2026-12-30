//! Read-only operations of the desktop CLI. Unknown verbs are left to the
//! existing signed client before reading input or contacting a device.
use rd_controller::{Controller, Peer};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

mod attached;
mod call;
mod preferences;
mod reports;
mod worker;
pub use reports::recent_errors;
pub use worker::run_worker;

fn request_id() -> io::Result<String> {
    let id = rd_local_api::identifier()?;
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &id[..8],
        &id[8..12],
        &id[12..16],
        &id[16..20],
        &id[20..]
    ))
}

pub fn connected(request: &Value, root: &Path, cancel: &AtomicBool) -> Option<io::Result<Value>> {
    attached::connected(request, root, cancel)
}

fn discovery(mut peers: Vec<Peer>, fallback: bool) -> Value {
    // PeerDiscovery.FindAsync lists LAN replies before relay-only invitations.
    // The controller has already reconciled identities in roster order.
    peers.sort_by_key(|peer| peer.host.eq_ignore_ascii_case(&peer.support_id));
    let rows = peers
        .into_iter()
        .filter(|p| p.online && !p.host.trim().is_empty())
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

fn query(verb: &str, root: &Path, option: Option<&str>) -> io::Result<(Value, i32)> {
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
        "auto-wan" => {
            let enabled = preferences::auto_wan(root, option)?;
            Ok((json!({"ok":true,"enabled":enabled}), 0))
        }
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
    let (exit, text) = execute(args, root)?;
    let mut out = io::stdout().lock();
    let written = out.write_all(text.as_bytes()).and_then(|_| out.flush());
    Some(written.map_or(2, |()| exit))
}

fn execute(args: &[String], root: &Path) -> Option<(i32, String)> {
    if args.first()? != "cli" {
        return None;
    }
    let verb = args.get(1).map(String::as_str).unwrap_or("help");
    // Let the installed host handle named options such as --data-root.
    if let [_, _, flag, path] = args
        && verb == "call"
        && flag == "--request"
        && !path.starts_with("--")
    {
        let response = match Controller::native_connection_id(root) {
            Ok(None) => return None,
            Ok(Some(id)) => call::run(root, path, &id),
            Err(error) => Err(error),
        };
        return Some(output(response));
    }
    let plain = args.iter().skip(2).all(|s| !s.starts_with("--"));
    let option = args.get(2).map(String::as_str);
    match (verb, args.len()) {
        ("help", _) if plain => {
            // Windows Console.WriteLine ends each command with CRLF. Embedded
            // linefeeds in the two longer help messages are literal LF.
            let help = include_str!("help.txt")
                .trim_end()
                .replace("\r\n", "\n")
                .replace("\nRemoteDebugger cli ", "\r\nRemoteDebugger cli ");
            return Some((0, format!("{help}\r\n")));
        }
        ("check-video", _) if plain => {
            return Some(match rd_video::check_runtime() {
                Ok(()) => (0, String::new()),
                Err(e) => (1, format!("{e}\r\n")),
            });
        }
        ("platform-status", 2) => {
            let (install, state) = rd_local_api::support_paths().ok()?;
            let result = unprovisioned(&install, &state)?;
            return Some((0, format!("{result}\r\n")));
        }
        ("auto-wan", _) if plain => match option {
            Some("on" | "off") if args.len() != 3 => return None,
            Some("on" | "off" | "status") => {}
            _ => {
                let result = json!({"ok":false,"error":"transport_or_input",
                    "message":"Use auto-wan on, off or status on the receiving PC."});
                return Some((2, format!("{result}\r\n")));
            }
        },
        ("device-id" | "admin-status" | "discover" | "updater-status", 2) => {}
        _ => return None,
    }
    Some(output(query(verb, root, option)))
}

fn output(response: io::Result<(Value, i32)>) -> (i32, String) {
    let (result, exit) = response.unwrap_or_else(|e| {
        let error = match e.kind() {
            io::ErrorKind::PermissionDenied => "access_denied",
            io::ErrorKind::Interrupted => "cancelled",
            _ => "transport_or_input",
        };
        (json!({"ok":false,"error":error,"message":e.to_string()}), 2)
    });
    (exit, format!("{result}\r\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_help_and_auto_wan_errors_match_the_windows_cli() {
        let run = |line: &str| {
            execute(
                &line
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
                Path::new(""),
            )
            .unwrap()
        };
        let (exit, help) = run("cli");
        assert_eq!(exit, 0);
        assert_eq!(run("cli help discover").1, help);
        assert_eq!(help.matches("\r\n").count(), 3);
        assert_eq!(help.lines().count(), 5);
        for line in [
            "cli auto-wan",
            "cli auto-wan STATUS",
            "cli auto-wan invalid",
        ] {
            let (exit, message) = run(line);
            assert_eq!(exit, 2);
            assert_eq!(
                serde_json::from_str::<Value>(&message).unwrap(),
                json!({
                    "ok":false,"error":"transport_or_input",
                    "message":"Use auto-wan on, off or status on the receiving PC."
                })
            );
        }
    }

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
    fn discover_lists_lan_before_relay_without_reordering_each_source() {
        let relay = "RD-1234-1234-1234-1234";
        let found = discovery(
            [relay, "192.0.2.7", "192.0.2.2"]
                .into_iter()
                .map(|host| Peer {
                    host: host.into(),
                    online: true,
                    support_id: if host == relay {
                        relay.into()
                    } else {
                        String::new()
                    },
                    ..Peer::default()
                })
                .collect(),
            false,
        );
        let hosts: Vec<_> = found["peers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["host"].as_str().unwrap())
            .collect();
        assert_eq!(hosts, ["192.0.2.7", "192.0.2.2", relay]);
    }

    #[test]
    fn wan_preference_only_uses_the_user_marker_and_preserves_unexpected_content() -> io::Result<()>
    {
        let sandbox = std::env::current_exe()?.with_file_name(rd_local_api::identifier()?);
        std::fs::create_dir(&sandbox)?;
        let root = sandbox.join("fixture");
        let run = |arg: &str| {
            let (code, text) =
                execute(&["cli".into(), "auto-wan".into(), arg.into()], &root).unwrap();
            (code, serde_json::from_str::<Value>(&text).unwrap())
        };
        assert_eq!(run("status").1["enabled"], true);
        assert!(!root.exists());
        for arg in ["off", "off", "on", "on"] {
            assert_eq!(run(arg), (0, json!({"ok":true,"enabled":arg == "on"})));
            assert_eq!(run("status").1["enabled"], arg == "on");
        }
        let marker = root.join("automatic-wan.disabled");
        std::fs::write(&marker, "unrelated")?;
        for arg in ["on", "off"] {
            assert_eq!(run(arg).1["error"], "access_denied");
            assert_eq!(std::fs::read(&marker)?, b"unrelated");
        }
        std::fs::remove_file(marker)?;
        std::fs::remove_dir(root)?;
        std::fs::remove_dir(sandbox)
    }

    #[test]
    fn scoped_or_unsupported_verbs_are_left_untouched() {
        for line in [
            "cli device-id --new",
            "cli admin-status --data-root X",
            "cli updater-status --data-root X",
            "cli updater-status --check",
            "cli auto-wan off --data-root X",
            "cli auto-wan on --worker",
            "cli auto-wan status --data-root X",
            "cli help --unattended-agent",
            "CLI help",
            "cli version",
            "cli connected --request -",
            "cli platform-provision",
            "cli call --request - --connection X",
            "cli call --request - --data-root X",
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
