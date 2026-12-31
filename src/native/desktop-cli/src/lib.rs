//! Shared CLI operations for the desktop launcher and Windows host.
use rd_controller::{Controller, Peer};
use serde_json::{Value, json};
use std::{io, path::Path, sync::atomic::AtomicBool};

mod attached;
mod call;
mod catalog;
pub mod console;
mod platform;
mod preferences;
mod reports;
mod user_context;
pub mod viewer;
mod wake;
mod worker;
pub use attached::{SavedScope, save_screenshot};
pub use call::diagnostic;
pub use platform::preflight as platform_preflight;
pub use reports::recent_errors;
pub use worker::{
    WORKER_LINE_BYTES, parse_worker_line, run_worker, run_worker_dispatch, run_worker_with,
};

pub fn request_id() -> io::Result<String> {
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

/// Bind a read to the viewer captured before waiting for its request.
pub fn connected_for_viewer(
    request: &Value,
    root: &Path,
    cancel: &AtomicBool,
    viewer: &str,
) -> Option<io::Result<Value>> {
    attached::connected_for(request, root, cancel, Some(viewer))
}

fn discovery(mut peers: Vec<Peer>, fallback: bool) -> Value {
    // Keep LAN replies first, preserving the reconciled roster order.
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
            Ok((
                json!({"ok":true,"enabled":enabled,"preferenceOnly":true,
                "routerMappingAvailable":false,
                "message":"This setting controls temporary WAN addresses offered to this controller. It does not open router ports."}),
                0,
            ))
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
    Some(if console::write(&text) { exit } else { 2 })
}

// Only these queries can select another profile. Match every argument before
// reading it so that mutation flags and connection options stay with their owner.
fn read_profile<'a>(verb: &str, args: &'a [String], default: &'a Path) -> Option<&'a Path> {
    let tail = match (verb, args) {
        ("device-id" | "admin-status" | "discover" | "updater-status", rest) => rest,
        ("auto-wan", [action, rest @ ..]) if action == "status" => rest,
        _ => return None,
    };
    match tail {
        [] => Some(default),
        [flag, path] if flag == "--data-root" && Path::new(path).is_absolute() => {
            Some(Path::new(path))
        }
        _ => None,
    }
}

fn snapshot_options(args: &[String]) -> Option<(&str, i32)> {
    let (path, monitor) = match args {
        [f, path] if f == "--file" => (path, 0),
        [f, path, m, n] | [m, n, f, path] if f == "--file" && m == "--monitor" => {
            (path, n.parse().ok()?)
        }
        _ => return None,
    };
    (!path.starts_with("--") && !path.is_empty() && monitor >= -1).then_some((path, monitor))
}

/// Only an unscoped diagnostic request can borrow a native grant.
pub fn diagnostic_path(args: &[String]) -> Option<&str> {
    if let [cli, verb, flag, path] = args
        && cli == "cli"
        && verb == "call"
        && flag == "--request"
        && !path.starts_with("--")
    {
        return Some(path);
    }
    None
}

/// Execute without touching stdout when embedded by the signed Windows host.
/// None is only returned before consuming stdin or starting an operation.
pub fn execute(args: &[String], root: &Path) -> Option<(i32, String)> {
    if args.first()? != "cli" {
        return None;
    }
    let verb = args.get(1).map(String::as_str).unwrap_or("help");
    if let Some(result) = catalog::run(args, root) {
        return Some(output(result));
    }
    if let Some(result) = wake::run(args, root) {
        return Some(output(result));
    }
    let option = args.get(2).map(String::as_str);
    if let Some(profile) = read_profile(verb, args.get(2..).unwrap_or_default(), root) {
        // Only the signed application host owns the LAN discovery callback.
        // An unreadable or malformed private profile must never fall back to LAN.
        if verb == "discover"
            && matches!(std::fs::symlink_metadata(profile.join("internet.dpapi")), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return None;
        }
        return Some(output(query(verb, profile, option)));
    }
    if verb == "screenshot" {
        let (file, monitor) = snapshot_options(&args[2..])?;
        return Some(output(match Controller::native_connection_id(root) {
            Ok(None) => return None,
            Ok(Some(id)) => attached::screenshot(root, &id, file, monitor),
            Err(error) => Err(error),
        }));
    }
    if let Some(path) = diagnostic_path(args) {
        let response = match Controller::native_connection_id(root) {
            Ok(None) => return None,
            Ok(Some(id)) => call::run(root, path, &id),
            Err(error) => Err(error),
        };
        return Some(output(response));
    }
    let plain = args.iter().skip(2).all(|s| !s.starts_with("--"));
    match (verb, args.len()) {
        ("help", _) if plain => {
            let help = include_str!("help.txt")
                .lines()
                .collect::<Vec<_>>()
                .join("\r\n");
            return Some((0, format!("{help}\r\n")));
        }
        ("check-video", _) if plain => {
            return Some(match rd_video::check_runtime() {
                Ok(()) => (0, String::new()),
                Err(e) => (1, format!("{e}\r\n")),
            });
        }
        ("platform-status", 2) => {
            let (install, state) = match rd_local_api::support_paths() {
                Ok(paths) => paths,
                Err(error) => return Some(output(Err(error))),
            };
            let result = platform::status(&install, &state)?;
            return Some(output(Ok((result, 0))));
        }
        ("auto-wan", _) if plain => match option {
            Some("status") => return None,
            Some("on" | "off") if args.len() != 3 => return None,
            Some("on" | "off") => {}
            _ => {
                let result = json!({"ok":false,"error":"transport_or_input",
                    "message":"Use auto-wan on, off or status on the receiving PC."});
                return Some((2, format!("{result}\r\n")));
            }
        },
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
    fn snapshot_keeps_scoped_connections_with_their_owner() {
        let parse = |s: &str| {
            let args = s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
            snapshot_options(&args).map(|(_, m)| m)
        };
        assert_eq!(parse("--file image.jpg"), Some(0));
        assert_eq!(parse("--file image.jpg --monitor -1"), Some(-1));
        assert_eq!(parse("--monitor 2 --file image.jpg"), Some(2));
        assert_eq!(parse("--file image.jpg --connection other"), None);
        assert_eq!(parse("--file image.jpg --monitor -2"), None);
    }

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
        assert_eq!(help.matches("\r\n").count(), help.lines().count());
        assert!(
            help.contains("local preference only") && help.contains("cannot update another PC")
        );
        for item in ["UUID", "docs/CLI.md", "docs/MCP.md"] {
            assert!(help.contains(item), "Missing {item} from CLI help");
        }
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
            let (code, response) = run(arg);
            assert_eq!(code, 0);
            assert_eq!(response["enabled"], arg == "on");
            assert_eq!(response["preferenceOnly"], true);
            assert_eq!(response["routerMappingAvailable"], false);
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
    fn scoped_reads_select_only_the_requested_profile() -> io::Result<()> {
        let default = Path::new(r"C:\RD default");
        let root = std::env::current_exe()?.with_file_name(rd_local_api::identifier()?);
        let scoped = ["--data-root".into(), root.to_string_lossy().into_owned()];
        for verb in ["device-id", "admin-status", "discover", "updater-status"] {
            assert_eq!(read_profile(verb, &[], default), Some(default));
            assert_eq!(read_profile(verb, &scoped, default), Some(root.as_path()));
        }
        std::fs::create_dir(&root)?;
        assert!(execute(&["cli".into(), "discover".into()], &root).is_none());
        let marker = root.join("automatic-wan.disabled");
        std::fs::write(&marker, b"preserve")?;
        let args = [
            "cli".into(),
            "auto-wan".into(),
            "status".into(),
            scoped[0].clone(),
            scoped[1].clone(),
        ];
        let (exit, json) = execute(&args, default).unwrap();
        assert_eq!(exit, 0);
        assert_eq!(serde_json::from_str::<Value>(&json)?["enabled"], false);
        assert_eq!(std::fs::read(&marker)?, b"preserve");
        std::fs::remove_file(marker)?;
        std::fs::remove_dir(root)
    }

    #[test]
    fn scoped_or_unsupported_verbs_are_left_untouched() {
        for line in [
            "cli device-id --new",
            r"cli device-id --data-root C:\RD --new",
            r"cli discover --data-root C:\RD --connection X",
            r"cli admin-status --data-root C:\RD --data-root D:\RD",
            r"cli auto-wan off --data-root C:\RD",
            r"cli auto-wan status --data-root C:\RD --worker",
            "cli updater-status --data-root",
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
