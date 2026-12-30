//! Explicit controller-side wake. Never start discovery or a support session.
use rd_controller::{Controller, WakeSettings};
use serde_json::{Value, json};
use std::{io, path::Path};

fn settings(options: &[String]) -> io::Result<WakeSettings> {
    let usage = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use wake --mac MAC [--address HOST] [--port PORT].",
        )
    };
    let (mut mac, mut host, mut port) = (None, None, None);
    for pair in options.chunks(2) {
        let [key, value] = pair else {
            return Err(usage());
        };
        let field = match key.as_str() {
            "--mac" => &mut mac,
            "--address" => &mut host,
            "--port" => &mut port,
            _ => return Err(usage()),
        };
        if value.starts_with("--") || field.replace(value.as_str()).is_some() {
            return Err(usage());
        }
    }
    let port = port.unwrap_or("9").trim().parse().map_err(|_| usage())?;
    WakeSettings::new(mac.ok_or_else(usage)?, host.unwrap_or(""), port)
}

pub(super) fn run(args: &[String], root: &Path) -> Option<io::Result<(Value, i32)>> {
    let [cli, verb, options @ ..] = args else {
        return None;
    };
    if cli != "cli" || verb != "wake" || options.iter().any(|arg| arg == "--data-root") {
        return None;
    }
    if !rd_controller::is_admin(root) {
        return Some(Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Only an enrolled controller can discover or support another device.",
        )));
    }
    // Older LAN-only profiles have no private relay enrollment. The signed
    // host alone can validate those. Never fall back after starting a send.
    if matches!(root.join("internet.dpapi").try_exists(), Ok(false)) {
        return None;
    }
    Some(Controller::open(root).and_then(|controller| {
        let data = controller.send_cli_wake(settings(options)?)?;
        Ok((json!({"ok":true,"data":data}), 0))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn explicit_mac_preserves_defaults_and_validates_every_option_before_sending() {
        let default = settings(&args("--mac 0200000000ab")).unwrap();
        assert_eq!(default.mac_address, "02:00:00:00:00:AB");
        assert_eq!(default.port, 9);
        assert!(default.destination.is_empty());
        let named = settings(&args("--port 7 --mac 02-00-00-00-00-ab --address PC.test")).unwrap();
        assert_eq!((named.port, named.destination.as_str()), (7, "pc.test"));
        for line in [
            "",
            "--mac 010000000000",
            "--mac 0200000000ab --address",
            "--mac 0200000000ab --port 0",
            "--mac 0200000000ab --port 65536",
            "--mac 0200000000ab --address [::1]",
            "--mac 0200000000ab --port 7 --port 9",
        ] {
            assert!(settings(&args(line)).is_err(), "{line}");
        }
    }

    #[test]
    fn scoped_profiles_stay_with_the_host_and_missing_authority_fails_closed() {
        let root = Path::new("");
        assert!(run(&args("cli wake --data-root X"), root).is_none());
        let result = run(&args("cli wake --mac 0200000000ab"), root).unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
