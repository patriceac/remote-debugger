//! Windows CLI workflows. Only live host services and the existing protected
//! connection store need callbacks. Parsing and profile selection stay here.
use rd_controller::Controller;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

type Invoke<'a> = dyn Fn(&Value) -> io::Result<Value> + 'a;

fn text<'a>(v: &'a Value, key: &str) -> io::Result<&'a str> {
    v[key]
        .as_str()
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn check_local(root: &Path, invoke: &Invoke<'_>) -> io::Result<Value> {
    // Never use a caller-provided identity, updater, destination or data root.
    let controller = Controller::open(root)?;
    let (install, _) = rd_local_api::support_paths()?;
    let path = install
        .parent()
        .ok_or(io::ErrorKind::InvalidData)?
        .join("Updater/enrolled.txt");
    let enrolled = fs::read_to_string(path)?;
    let updater = enrolled.strip_prefix('\u{feff}').unwrap_or(&enrolled);
    let fingerprint = controller.local_update_target(updater)?;
    let data =
        invoke(&json!({"action":"CliCheckNow","fingerprint":fingerprint,"updater":updater}))?;
    Ok(json!({"ok":true,"data":data}))
}

fn setup(job: &Value) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(text(job, "file")?)?
        .take(16385)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 16384 {
        return Err(io::Error::other("Setup file is too large."));
    }
    Ok(bytes)
}

fn stage(
    root: &Path,
    file: &str,
    bytes: &[u8],
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    check()?;
    fs::create_dir_all(root)?;
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    check()?;
    tmp.persist(root.join(file))?;
    Ok(())
}

fn pairing_target(job: &Value, peers: &Value, pin: &str) -> io::Result<(Value, String)> {
    let host = text(job, "host")?;
    let discovered = peers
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
    if let Some(peer) = discovered {
        return Ok((peer.clone(), pin.to_owned()));
    }
    let is_id = host
        .trim()
        .get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("RD-"));
    let id = job["supportId"]
        .as_str()
        .unwrap_or(if is_id { host } else { "" });
    Ok((
        json!({"name":host,"host":host,"port":job["port"],
        "fingerprint":job["fingerprint"],"supportId":id,"platform":""}),
        String::new(),
    ))
}

pub(super) fn run(
    job: &Value,
    invoke: &Invoke<'_>,
    cancelled: &dyn Fn() -> bool,
    default_root: &Path,
) -> io::Result<(i32, String)> {
    let check = || -> io::Result<()> {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    };
    let call = |request: &Value| {
        check()?;
        invoke(request)
    };
    check()?;
    if !default_root.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let operation = text(job, "operation")?;
    let scoped = job["root"].as_str().map(std::path::absolute).transpose()?;
    let root = scoped.as_deref().unwrap_or(default_root);
    let reply = match operation {
        "CheckLocal" => check_local(default_root, &call)?,
        "Reactivate" => {
            call(&json!({"action":"CliReactivate","root":root}))?;
            let fingerprint = rd_controller::device_fingerprint(root).map_err(|_| {
                io::Error::other("Start the receiver to create this device's identity.")
            })?;
            json!({"name":rd_local_api::machine_name()?,"fingerprint":fingerprint})
        }
        "Approve" => {
            let device =
                json!({"fingerprint":job["fingerprint"],"name":job["name"],"platform":"windows"});
            rd_controller::roster(&json!({"devices":[device]}), "")?;
            Controller::open(root)?.check_role()?;
            call(&json!({"action":"CliApprove","root":root,"device":device}))?;
            json!({"ok":true,"device":device})
        }
        "AdminImport" => {
            if !rd_controller::is_admin(root) {
                let bytes = setup(job)?;
                crate::protected_setup::validated_profile(&bytes)
                    .ok_or(io::ErrorKind::InvalidData)?;
                stage(root, "admin.pending.rdadmin", &bytes, &check)?;
            }
            json!({"ok":true,"staged":true})
        }
        "AdminDisable" => {
            let mut changed = false;
            for name in ["update-admin.dpapi", "admin.pending.rdadmin"] {
                match fs::remove_file(root.join(name)) {
                    Ok(()) => changed = true,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error),
                }
            }
            json!({"ok":true,"isAdmin":false,"changed":changed})
        }
        "NetworkProfile" => {
            let profile = Controller::signed_network_profile(root)?;
            check()?;
            fs::write(text(job, "file")?, serde_json::to_vec(&profile)?)?;
            json!({"ok":true})
        }
        "InternetImport" => {
            let bytes = setup(job)?;
            let profile: Value = serde_json::from_slice(&bytes)?;
            if profile["format"] == "RemoteDebugger.Network.v1" {
                // Installer enrollment verifies the authority, checks any existing
                // profile, and ensures the Windows certificate exists as one operation.
                call(&json!({"action":"CliImportNetwork","root":root,"profile":profile}))?;
            } else {
                let id = crate::protected_setup::validated_profile(&bytes)
                    .ok_or_else(|| io::Error::other("Use an encrypted private setup file."))?;
                if !Controller::matches_active_profile(root, &id)? {
                    stage(root, "internet.pending.rdrelay", &bytes, &check)?;
                }
            }
            json!({"ok":true,"configured":true})
        }
        "PlatformStatus" | "Provision" => {
            let provision = operation == "Provision";
            let status =
                call(&json!({"action":if provision {"CliProvision"} else {"CliPlatformStatus"}}))?;
            let ready = status["provisioned"]
                .as_bool()
                .ok_or(io::ErrorKind::InvalidData)?;
            let receipt = rd_local_api::support_paths()?
                .1
                .join("provisioning-receipt.json");
            json!({"ok":!provision || ready,"status":status,"receipt":receipt})
        }
        "LanDiscovery" => {
            let (private, peers) = crate::peer_discovery::nearby(root, 2500, cancelled)?;
            if private {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            json!({"ok":true,"peers":peers,"usedLanFallback":false})
        }
        "Pair" => {
            let fingerprint = text(job, "fingerprint")?;
            let pin = fingerprint.replace(':', "").to_ascii_uppercase();
            if !fingerprint.is_empty()
                && (pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "When supplied, --fingerprint must be a SHA-256 certificate fingerprint.",
                ));
            }
            let (_, peers) = crate::peer_discovery::nearby(root, 1500, cancelled)?;
            let (peer, expected) = pairing_target(job, &peers, &pin)?;
            let path = job["connection"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_else(|| default_root.join("controller.connection"));
            let connection = call(&json!({"action":"CliPair","root":root,"peer":peer,
                "pin":expected,"connection":path}))?;
            json!({"ok":true,"paired":true,"connection":connection})
        }
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    Ok((i32::from(reply["ok"] == false), format!("{reply}\r\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_preserves_the_selected_pin_and_scoped_import_rejects_plaintext() -> io::Result<()> {
        let pin = "AD".repeat(32);
        let peers =
            json!([{"host":"192.0.2.1","supportId":"RD-test","fingerprint":"AB".repeat(32)}]);
        let (peer, expected) = pairing_target(&json!({"host":"rd-test"}), &peers, &pin)?;
        assert_eq!(peer["host"], "192.0.2.1");
        assert_eq!(expected, pin);
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("scoped");
        let file = dir.path().join("setup");
        fs::write(&file, b"{}")?;
        for operation in ["AdminImport", "InternetImport"] {
            let job = json!({"operation":operation,"root":root,"file":file});
            assert!(
                run(
                    &job,
                    &|_| panic!("unexpected callback"),
                    &|| false,
                    dir.path()
                )
                .is_err()
            );
        }
        assert!(!root.exists());
        Ok(())
    }

    #[test]
    fn provision_reports_missing_service_as_operation_failure_only_on_apply() {
        for (operation, expected) in [("Provision", 1), ("PlatformStatus", 0)] {
            let (exit, _) = run(
                &json!({"operation":operation}),
                &|_| Ok(json!({"provisioned":false})),
                &|| false,
                &std::env::temp_dir(),
            )
            .unwrap();
            assert_eq!(exit, expected);
        }
    }
}
