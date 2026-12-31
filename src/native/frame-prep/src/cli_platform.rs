//! Windows CLI workflows. The registered host authenticates the local broker
//! and the controller retains ownership of private profiles and grants.
use rd_controller::Controller;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

mod broker;
mod installer;
mod provision;
mod update;
mod upgrade;
pub(crate) use broker::status;
pub(crate) use broker::{
    broker_call, broker_query, live_status, update_check_pipe, verify_service_pipe,
};
pub(crate) use installer::{installer_request, protected_server};
pub(crate) use update::{replacement_pending, update_pending};
pub(crate) use upgrade::check_upgrade;

pub(crate) fn ensure_identity(root: &Path) -> io::Result<String> {
    Controller::ensure_identity(root)
}

/// Both sides of the signed-image comparison use the same pinned snapshot.
pub(crate) fn running_image() -> io::Result<Value> {
    let path = std::env::current_exe()?;
    rd_update_job::durable::safe(&path)?;
    let image = rd_update_job::pin_file(&path)?;
    let size = image.metadata()?.len();
    let publisher = crate::installer::DEBUGGER;
    let version = rd_update_job::Product::inspect(&path, publisher)?.version;
    let hash = rd_update_job::digest(&image)?;
    if !(1..=1_073_741_824).contains(&size) || hash != rd_controller::executable_hash()? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(json!({"path":path,"size":size,"sha256":hash,
        "fileVersion":version,"signerThumbprint":publisher}))
}

pub(crate) fn validate_network(root: &Path, profile: &Value) -> io::Result<()> {
    Controller::installer_profile(root, profile, false)
}

pub(crate) fn import_network(root: &Path, profile: &Value) -> io::Result<()> {
    Controller::installer_profile(root, profile, true)?;
    ensure_identity(root).map(drop)
}

fn text<'a>(v: &'a Value, key: &str) -> io::Result<&'a str> {
    v[key]
        .as_str()
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn check_local(root: &Path, cancelled: &dyn Fn() -> bool) -> io::Result<Value> {
    // Never use a caller-provided identity, updater, destination or data root.
    let controller = Controller::open(root)?;
    let (install, _) = rd_local_api::support_paths()?;
    let path = install
        .parent()
        .ok_or(io::ErrorKind::InvalidData)?
        .join("Updater/enrolled.txt");
    let mut enrolled = String::new();
    rd_update_job::pin_file(&path)?
        .take(68)
        .read_to_string(&mut enrolled)?;
    let updater = enrolled.strip_prefix('\u{feff}').unwrap_or(&enrolled);
    let data = controller.check_local_update(updater, cancelled)?;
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

fn pairing_target(job: &Value, peers: &Value, pin: &str) -> io::Result<rd_controller::Peer> {
    let host = text(job, "host")?;
    if host.trim().is_empty() {
        return Err(io::Error::other("Missing pairing host."));
    }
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
    let is_id = host
        .trim()
        .get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("RD-"));
    let selected = discovered.unwrap_or(job);
    let fingerprint = if discovered.is_some() {
        let actual = text(selected, "fingerprint")?.to_ascii_uppercase();
        if !pin.is_empty() && actual != pin {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The selected device's identity changed.",
            ));
        }
        actual
    } else {
        pin.to_owned()
    };
    Ok(rd_controller::Peer {
        host: text(selected, "host")?.to_owned(),
        port: selected["port"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|p| *p != 0)
            .ok_or(io::ErrorKind::InvalidInput)?,
        support_id: selected["supportId"]
            .as_str()
            .unwrap_or(if is_id { host } else { "" })
            .to_owned(),
        platform: selected["platform"].as_str().unwrap_or_default().to_owned(),
        fingerprint,
        online: true,
        ..Default::default()
    })
}

fn pairing_code(cancelled: &dyn Fn() -> bool) -> io::Result<zeroize::Zeroizing<String>> {
    use std::{io::IsTerminal, os::windows::io::AsRawHandle};
    use windows_sys::Win32::{Foundation::HANDLE, System::Console::*};
    struct Restore(HANDLE, u32);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe { SetConsoleMode(self.0, self.1) };
        }
    }
    let stdin = io::stdin();
    let _guard = if stdin.is_terminal() {
        let handle = stdin.as_raw_handle();
        let mut mode = 0;
        if unsafe { GetConsoleMode(handle, &mut mode) } == 0
            || unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Some(Restore(handle, mode))
    } else {
        None
    };
    crate::cli_remote::read_pairing_code(cancelled)
}

pub(super) fn run(
    job: &Value,
    cancelled: &dyn Fn() -> bool,
    default_root: &Path,
) -> io::Result<(i32, String)> {
    let check = || -> io::Result<()> {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    };
    check()?;
    if !default_root.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let operation = text(job, "operation")?;
    let scoped = job["root"].as_str().map(std::path::absolute).transpose()?;
    let root = scoped.as_deref().unwrap_or(default_root);
    let reply = match operation {
        "CheckLocal" => check_local(default_root, cancelled)?,
        "Reactivate" => {
            Controller::reactivate(root, None, cancelled)?;
            let fingerprint = rd_controller::device_fingerprint(root).map_err(|_| {
                io::Error::other("Start the receiver to create this device's identity.")
            })?;
            json!({"name":rd_local_api::machine_name()?,"fingerprint":fingerprint})
        }
        "Approve" => {
            let device =
                json!({"fingerprint":job["fingerprint"],"name":job["name"],"platform":"windows"});
            rd_controller::roster(&json!({"devices":[device]}), "")?;
            Controller::open(root)?.approve_windows(&device, cancelled)?;
            json!({"ok":true,"device":device})
        }
        "AdminImport" => {
            let active = rd_controller::is_admin(root);
            if !active {
                let bytes = setup(job)?;
                crate::protected_setup::validated_profile(&bytes)
                    .ok_or(io::ErrorKind::InvalidData)?;
                stage(root, "admin.pending.rdadmin", &bytes, &check)?;
            }
            json!({"ok":true,"staged":!active,"isAdmin":active})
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
            let configured = if profile["format"] == "RemoteDebugger.Network.v1" {
                // Installer enrollment verifies the authority, checks any existing
                // profile, and ensures the Windows certificate exists as one operation.
                check()?;
                import_network(root, &profile)?;
                true
            } else {
                let id = crate::protected_setup::validated_profile(&bytes)
                    .ok_or_else(|| io::Error::other("Use an encrypted private setup file."))?;
                let active = Controller::matches_active_profile(root, &id)?;
                if !active {
                    stage(root, "internet.pending.rdrelay", &bytes, &check)?;
                }
                active
            };
            json!({"ok":true,"configured":configured,"staged":!configured})
        }
        "PlatformStatus" | "Provision" => {
            let provision = operation == "Provision";
            let current = status(cancelled)?;
            let status = if provision && current["provisioned"] == false {
                provision::apply(cancelled)?
            } else {
                current
            };
            broker::report(status, provision, &rd_local_api::support_paths()?.1)?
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
            let (private, peers) = crate::peer_discovery::nearby(root, 1500, cancelled)?;
            let peer = pairing_target(job, &peers, &pin)?;
            let controller = Controller::open_desktop(root)?;
            if private == controller.lan_only() || private && peer.support_id.is_empty() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let path = job["connection"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_else(|| default_root.join("controller.connection"));
            let code = controller
                .lan_only()
                .then(|| pairing_code(cancelled))
                .transpose()?;
            controller.pair_saved(
                peer,
                code.as_ref().map(|value| value.trim()),
                &rd_local_api::machine_name()?,
                &path,
                cancelled,
            )?;
            json!({"ok":true,"paired":true,"connection":path})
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
        let peers = json!([{"host":"192.0.2.1","port":45832,"supportId":"RD-test","fingerprint":"AB".repeat(32)}]);
        let selected = json!({"host":"rd-test"});
        assert!(pairing_target(&selected, &peers, &pin).is_err());
        let peer = pairing_target(&selected, &peers, &"AB".repeat(32))?;
        assert_eq!(peer.host, "192.0.2.1");
        assert_eq!(peer.fingerprint, "AB".repeat(32));
        let manual = pairing_target(&json!({"host":"manual","port":45832}), &peers, &pin)?;
        assert_eq!(manual.fingerprint, pin);
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("scoped");
        let file = dir.path().join("setup");
        fs::write(&file, b"{}")?;
        for operation in ["AdminImport", "InternetImport"] {
            let job = json!({"operation":operation,"root":root,"file":file});
            assert!(run(&job, &|| false, dir.path()).is_err());
        }
        assert!(!root.exists());
        Ok(())
    }

    #[test]
    fn pending_setup_is_not_reported_as_active() -> io::Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("setup");
        let bytes = serde_json::to_vec(&json!({
            "format":"RemoteDebugger.ProtectedSetup.v1","profileId":"01".repeat(16),
            "salt":STANDARD.encode([0;16]),"nonce":STANDARD.encode([0;12]),
            "ciphertext":STANDARD.encode([0]),"tag":STANDARD.encode([0;16])
        }))?;
        fs::write(&file, &bytes)?;
        for (operation, active, pending) in [
            ("AdminImport", "isAdmin", "admin.pending.rdadmin"),
            ("InternetImport", "configured", "internet.pending.rdrelay"),
        ] {
            let root = dir.path().join(operation);
            let job = json!({"operation":operation,"root":root,"file":file});
            let (code, response) = run(&job, &|| false, dir.path())?;
            let result: Value = serde_json::from_str(&response)?;
            assert_eq!(code, 0);
            assert!(result["staged"] == true && result[active] == false);
            assert_eq!(fs::read(root.join(pending))?, bytes);
        }
        Ok(())
    }

    #[test]
    fn provision_reports_missing_service_as_operation_failure_only_on_apply() {
        for provision in [true, false] {
            let reply =
                broker::report(json!({"provisioned":false}), provision, Path::new("root")).unwrap();
            assert_eq!(reply["ok"], !provision);
        }
    }
}
