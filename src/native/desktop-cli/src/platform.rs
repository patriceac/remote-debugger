//! Preflight for the local support service. Only the exact registered application
//! can open the broker pipe. Never infer a live or trusted service from files.
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, absolute},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    #[serde(alias = "RegisteredApplicationPath")]
    registered_application_path: Option<String>,
    #[serde(alias = "PublisherThumbprint")]
    publisher_thumbprint: Option<String>,
    #[serde(alias = "ServiceVersion")]
    service_version: Option<String>,
}

fn registration(install: &Path, state: &Path) -> io::Result<Option<Registration>> {
    let service = install.join("RemoteDebugger.Support.exe");
    let config = state.join("platform.json");
    for path in [&service, &config] {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
            Ok(meta) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(meta) if !meta.is_file() => return Ok(None),
            _ => {}
        }
    }
    let _directory = super::preferences::directory(state)?;
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(config)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    const LIMIT: u64 = 65536;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Ok(Some(
        serde_json::from_slice::<Option<Registration>>(json)?.unwrap_or_default(),
    ))
}

pub(super) fn status(install: &Path, state: &Path) -> Option<Value> {
    let expected = install.parent()?.join("RemoteDebugger.exe");
    preflight(install, state, &expected)
}

/// Return an offline failure, or require the signed host's verified IPC probe.
pub fn preflight(install: &Path, state: &Path, host: &Path) -> Option<Value> {
    let (availability, message, config) = match registration(install, state) {
        Ok(None) => ("NotProvisioned",
            "Privileged local support is not provisioned. The first setup requires one explicit Windows administrator consent.".to_owned(),
            Registration::default()),
        Err(e) => ("Unavailable",
            format!("The protected support configuration cannot be read. Reprovision local support. {e}"),
            Registration::default()),
        Ok(Some(config)) => {
            let expected = install.parent()?.join("RemoteDebugger.exe");
            if let Some(path) = config.registered_application_path.as_deref()
                && let Ok(path) = absolute(path)
                && path.as_os_str().eq_ignore_ascii_case(expected.as_os_str())
                && host.as_os_str().eq_ignore_ascii_case(expected.as_os_str())
            {
                // This is the one case that needs the protected broker's live
                // response. The paired host rechecks registration and verifies
                // the pipe's SCM identity under its 75-second deadline.
                return None;
            }
            ("IdentityRejected",
                "Privileged support is registered to another executable. Relaunch the signed Remote Debugger application in Program Files.".to_owned(),
                config)
        }
    };
    Some(json!({
        "ok":true,"receipt":state.join("provisioning-receipt.json"),
        "status":{"availability":availability,"provisioned":availability != "NotProvisioned",
            "available":false,"identityVerified":false,"firewallReady":false,
            "requiresAdministratorConsent":availability != "IdentityRejected","message":message,
            "registeredApplicationPath":config.registered_application_path,
            "publisherThumbprint":config.publisher_thumbprint,"serviceVersion":config.service_version,
            "interactiveInputAvailable":false}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_registration_needs_the_live_broker() -> io::Result<()> {
        let root = std::env::current_exe()?.with_file_name(rd_local_api::identifier()?);
        let install = root.join("Support");
        fs::create_dir_all(&install)?;
        let service = install.join("RemoteDebugger.Support.exe");
        let config = install.join("platform.json");
        let result = || status(&install, &install).unwrap()["status"].clone();
        assert_eq!(result()["availability"], "NotProvisioned");
        fs::write(&service, [])?;
        assert_eq!(result()["provisioned"], false);
        fs::write(&config, b"{")?;
        assert_eq!(result()["availability"], "Unavailable");
        fs::write(&config, vec![b' '; 65537])?;
        assert_eq!(result()["availability"], "Unavailable");
        let mut data = json!({"registeredApplicationPath": root.join("RemoteDebugger.Desktop.exe"),
            "registeredUserSid":"private", "serviceVersion":"0.12.7"});
        fs::write(&config, data.to_string())?;
        let rejected = result();
        assert_eq!(rejected["availability"], "IdentityRejected");
        assert_eq!(rejected["identityVerified"], false);
        assert_eq!(rejected["requiresAdministratorConsent"], false);
        assert_eq!(rejected["serviceVersion"], "0.12.7");
        assert!(!rejected.to_string().contains("private"));
        data["registeredApplicationPath"] = json!(root.join("REMOTEDebugger.exe"));
        fs::write(&config, format!("\u{feff}{data}"))?;
        assert!(status(&install, &install).is_none());
        assert_eq!(
            preflight(&install, &install, &root.join("portable.exe")).unwrap()["status"]["availability"],
            "IdentityRejected"
        );
        fs::remove_file(config)?;
        fs::remove_file(service)?;
        fs::remove_dir(install)?;
        fs::remove_dir(root)
    }
}
