//! Observe an existing controller transfer or the installed independent
//! updater. These are separate protocols. Neither can stage a new file.
use super::{
    DEBUGGER_PUBLISHER, DENIED, INVALID, Path, Paths, Value, digest_id, durable, guid, io, json,
    version,
};
use crate::deployment;
use rd_update_job::{service::trial, storage::Release};
use serde::Deserialize;
use std::io::Read;

#[derive(Deserialize)]
struct Transfer {
    candidate: Candidate,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    sha256: String,
    signer_thumbprint: String,
    size: u64,
}

/// Read only reserved names in this signed-in user's existing transfer folder.
/// The approved session fixes the candidate hash. Never deserialize reconnect
/// details, follow a candidate path, or open the partial image for its contents.
pub(super) fn progress(root: &Path, args: &Value, binary: &str) -> io::Result<Value> {
    use super::super::files::open_readonly;
    let id = args["transactionId"]
        .as_str()
        .filter(|s| guid(s))
        .ok_or(INVALID)?;
    if !digest_id(binary) {
        return Err(DENIED.into());
    }
    let folder = root.join("updates");
    durable::safe(&folder)?;
    let _directory = open_readonly(&folder, false)?;
    let meta = open_readonly(&folder.join(format!("{id}.json")), true)?;
    const LIMIT: u64 = 65536;
    let info = meta.metadata()?;
    if !info.is_file() || info.len() > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = zeroize::Zeroizing::new(vec![0u8; info.len() as usize]);
    (&meta).read_exact(&mut bytes)?;
    let Transfer { candidate } = durable::decode(&bytes)?;
    if candidate.sha256 != binary || candidate.signer_thumbprint != DEBUGGER_PUBLISHER {
        return Err(DENIED.into());
    }
    let partial = open_readonly(&folder.join(format!("{id}.partial.exe")), false)?.metadata()?;
    let size = candidate.size;
    if !partial.is_file() || !(1..=1 << 30).contains(&size) || partial.len() > size {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(json!({"transactionId":id, "offset":partial.len(), "size":size}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    #[serde(flatten)]
    release: Release,
    updater_version: String,
    state: String,
    #[serde(rename = "at", with = "time::serde::rfc3339")]
    _at: time::OffsetDateTime,
}

/// A poll receipt records the last observed release, which can legitimately
/// precede the running build. It never authenticates the installer or broker.
pub(super) fn independent(paths: &Paths) -> io::Result<bool> {
    let bytes = durable::read(&paths.install.join("ready.json"), 16384)?;
    let value: Receipt = durable::decode(&bytes)?;
    value.release.validate()?;
    // The local installer can upgrade the signed updater between polls.
    // Check both versions independently. The receipt is historical.
    version(&value.updater_version)?;
    Ok(matches!(
        value.state.as_str(),
        "ready" | "installing" | "installed" | "deferred" | "failed" | "recovered"
    ) && !paths.install.join("removing").try_exists()?
        && trial::registered_updater(paths)?
        && deployment::updater_version(paths).is_ok())
}

/// A snapshot's platform status came from the authenticated update RPC, not
/// the broader platform inventory. An independent poll cannot replace that RPC.
pub(super) fn platform(agent: &Value, available: bool, installed: bool) -> Value {
    let provisioned = available || installed;
    json!({"availability":if available {"Ready"} else {"Unavailable"},
        "provisioned":provisioned,"available":available,"identityVerified":available,
        "firewallReady":false,"requiresAdministratorConsent":!provisioned,
        "message":if available {"Privileged update service is ready."} else {"The installed update service is unavailable."},
        "registeredApplicationPath":available.then_some(&agent["path"]),
        "publisherThumbprint":available.then_some(&agent["signerThumbprint"]),
        "serviceVersion":null,"interactiveInputAvailable":false})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_a_matching_transfer_returns_counts_and_never_its_metadata() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let folder = root.join("updates");
        fs::create_dir(&folder)?;
        let binary = "A".repeat(64);
        let id = "bbd2d69fbb084117b40961a50d34aa44";
        let args = json!({"transactionId":id});
        assert_eq!(
            progress(root, &args, &binary).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::write(
            folder.join(format!("{id}.json")),
            json!({
                "candidate":{"size":9,"sha256":binary,"signerThumbprint":DEBUGGER_PUBLISHER},
                "reconnect":{"ticket":"not part of the reply"}
            })
            .to_string(),
        )?;
        let partial = folder.join(format!("{id}.partial.exe"));
        fs::write(&partial, b"abc")?;
        assert_eq!(
            progress(root, &args, &binary)?,
            json!({"transactionId":id,"offset":3,"size":9})
        );
        assert_eq!(
            progress(root, &args, &"B".repeat(64)).unwrap_err().kind(),
            DENIED
        );
        fs::write(&partial, b"0123456789")?;
        assert_eq!(
            progress(root, &args, &binary).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::write(&partial, b"abc")?;
        fs::hard_link(&partial, folder.join("linked"))?;
        assert_eq!(progress(root, &args, &binary).unwrap_err().kind(), DENIED);
        Ok(())
    }

    #[test]
    fn snapshot_status_uses_only_the_authenticated_update_reply() {
        let agent = json!({"path":"installed.exe","signerThumbprint":DEBUGGER_PUBLISHER});
        let ready = platform(&agent, true, true);
        assert!(ready["available"] == true && ready["identityVerified"] == true);
        assert_eq!(ready["registeredApplicationPath"], agent["path"]);
        assert!(ready["serviceVersion"].is_null() && ready["firewallReady"] == false);
        let offline = platform(&agent, false, true);
        assert!(offline["provisioned"] == true && offline["available"] == false);
        assert!(offline["publisherThumbprint"].is_null());
        assert_eq!(
            platform(&agent, false, false)["requiresAdministratorConsent"],
            true
        );
    }
}
