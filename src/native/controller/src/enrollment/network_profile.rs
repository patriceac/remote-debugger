//! Public installer profiles are authenticated before any profile files are
//! created. Only an already-unlocked private setup can replace a profile.
use super::*;
use crate::Controller;
use p256::{
    ecdsa::{VerifyingKey, signature::Verifier},
    pkcs8::DecodePublicKey,
};
use serde_json::{Value, json};

fn settings(data: &Value, legacy: bool) -> io::Result<Value> {
    let field = |key: &str| data[key].as_str().ok_or_else(denied);
    let mut group = data["groupId"].as_str().unwrap_or_default().to_owned();
    if !data["accessKey"].is_null() || !data["pairingKey"].is_null() {
        let access = field("accessKey")?;
        if !legacy || !is_hex(access, 64) || !is_hex(field("pairingKey")?, 64) {
            return Err(denied());
        }
        let derived = digest(Zeroizing::new(access.to_ascii_uppercase()).as_bytes());
        if !group.is_empty() && group != derived {
            return Err(denied());
        }
        group = derived;
    }
    let profile = Internet {
        relay_url: field("relayUrl")?.to_owned(),
        security_id: field("securityId")?.to_owned(),
        group_id: group,
        access_key: None,
        pairing_key: None,
    };
    profile.origin()?;
    Ok(
        json!({"securityId":profile.security_id,"groupId":profile.group_id,
        "relayUrl":profile.relay_url}),
    )
}

fn verified(data: &Value, authority: &str) -> io::Result<Value> {
    if data["format"] != "RemoteDebugger.Network.v1" {
        return Err(invalid("Invalid network profile."));
    }
    let public = settings(data, false)?;
    let field = |key: &str| data[key].as_str().ok_or_else(denied);
    let message = admin_message(
        &digest(field("securityId")?),
        field("groupId")?,
        "setup.network",
        &digest(field("relayUrl")?),
    )?;
    let signature = field("signature")?;
    if signature.len() > 256 {
        return Err(denied());
    }
    let key = VerifyingKey::from_public_key_der(&STANDARD.decode(authority).map_err(|_| denied())?)
        .map_err(|_| denied())?;
    let proof = Signature::from_slice(&STANDARD.decode(signature).map_err(|_| denied())?)
        .map_err(|_| denied())?;
    key.verify(message.as_bytes(), &proof)
        .map_err(|_| denied())?;
    Ok(public)
}

fn existing(root: &Path) -> io::Result<Option<(Value, bool)>> {
    if !root.is_absolute() {
        return Err(denied());
    }
    let path = root.join("internet.dpapi");
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut saved: Value = serde_json::from_slice(&read(&path)?)?;
    let legacy = !saved["accessKey"].is_null() || !saved["pairingKey"].is_null();
    let value = settings(&saved, true);
    for key in ["accessKey", "pairingKey"] {
        if let Some(Value::String(secret)) = saved.get_mut(key) {
            secret.zeroize();
        }
    }
    value.map(|profile| Some((profile, legacy)))
}

fn retire_legacy(root: &Path) -> io::Result<()> {
    for file in [
        "security-migration.dpapi",
        "security-relay-prepared.dpapi",
        "security-staged/internet-invitation.dpapi",
    ] {
        let path = root.join(file);
        if path.try_exists()? {
            rd_update_job::durable::safe(&path)?;
            remove_if_present(&path)?;
        }
    }
    Ok(())
}

impl Controller {
    /// Validate public profile fields before accepting an authenticated migration.
    pub fn public_network_settings(data: &Value) -> io::Result<Value> {
        settings(data, true)
    }

    /// Validate an existing profile without rewriting it during an upgrade.
    pub fn network_settings(root: &Path) -> io::Result<Option<Value>> {
        Ok(existing(root)?.map(|(data, _)| data))
    }

    /// Called only after an upgrade commits. Preserve the prior build's
    /// settings until then. Retrying after a crash only removes old snapshots.
    pub fn finalize_profile(root: &Path) -> io::Result<()> {
        let Some((public, legacy)) = existing(root)? else {
            return Ok(());
        };
        if legacy {
            crate::session::grant::retire_legacy_relay(root)?;
            save_protected(
                root,
                "internet.dpapi",
                &mut serde_json::to_vec(&public)?,
                false,
            )?;
        }
        retire_legacy(root)
    }

    /// Used after authenticating the encrypted administrator or private setup.
    pub fn save_network_settings(root: &Path, data: &Value) -> io::Result<()> {
        if !root.is_absolute() {
            return Err(denied());
        }
        let public = settings(data, true)?;
        fs::create_dir_all(root)?;
        save_protected(
            root,
            "internet.dpapi",
            &mut serde_json::to_vec(&public)?,
            false,
        )?;
        retire_legacy(root)
    }

    /// An installer may only join a fresh profile or recognize the same group.
    /// Existing settings and removal markers must survive unchanged.
    pub fn installer_profile(root: &Path, data: &Value, apply: bool) -> io::Result<()> {
        let incoming = verified(data, AUTHORITY)?;
        if let Some((active, _)) = existing(root)? {
            if active != incoming {
                return Err(invalid(
                    "The installer belongs to a different private network.",
                ));
            }
            if !apply {
                device_fingerprint(root)?;
            }
        } else if apply {
            fs::create_dir_all(root)?;
            save_protected(
                root,
                "internet.dpapi",
                &mut serde_json::to_vec(&incoming)?,
                true,
            )?;
            retire_legacy(root)?;
        }
        Ok(())
    }

    /// Concurrent setup must never replace a previously published identity.
    pub fn ensure_identity(root: &Path) -> io::Result<String> {
        if !root.is_absolute() {
            return Err(denied());
        }
        let path = root.join("identity.pfx.dpapi");
        if !path.try_exists()? {
            fs::create_dir_all(root)?;
            let mut identity = rd_update_job::identity::receiver()?;
            if let Err(error) = save_protected(root, "identity.pfx.dpapi", &mut identity, true)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(error);
            }
        }
        device_fingerprint(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_cutover_is_idempotent_and_preserves_local_grants() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("rd-profile-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let old = json!({"relayUrl":"https://example.test","securityId":"a".repeat(32),
            "accessKey":"B".repeat(64),"pairingKey":"C".repeat(64)});
        let snapshot = root.join("security-migration.dpapi");
        let connection = root.join("controller.connection");
        for relay in ["", "https://example.test"] {
            save_protected(
                &root,
                "internet.dpapi",
                &mut serde_json::to_vec(&old)?,
                false,
            )?;
            save_protected(
                &root,
                "controller.connection",
                &mut serde_json::to_vec(&json!({"relayUrl":relay,"obsolete":true}))?,
                false,
            )?;
            fs::write(&snapshot, [])?;
            Controller::finalize_profile(&root)?;
            assert!(!snapshot.exists());
            assert_eq!(connection.exists(), relay.is_empty());
            let path = root.join("internet.dpapi");
            let current: Value = serde_json::from_slice(&read(&path)?)?;
            assert_eq!(current, settings(&old, true)?);
            let encrypted = fs::read(&path)?;
            Controller::finalize_profile(&root)?;
            assert_eq!(fs::read(&path)?, encrypted);
        }
        fs::remove_file(root.join("internet.dpapi"))?;
        fs::remove_dir(&root)
    }

    #[test]
    fn installer_signature_binds_the_exact_origin_and_rejects_embedded_keys() {
        let secret = SecretKey::from_slice(&[42; 32]).unwrap();
        let authority =
            STANDARD.encode(secret.public_key().to_public_key_der().unwrap().as_bytes());
        let key = SigningKey::from(secret);
        let (relay, group, id) = ("https://example.test", "1".repeat(64), "a".repeat(32));
        let message = admin_message(&digest(&id), &group, "setup.network", &digest(relay)).unwrap();
        let signature: Signature = key.sign(message.as_bytes());
        let mut data = json!({"format":"RemoteDebugger.Network.v1","securityId":id,
            "groupId":group,"relayUrl":relay,"signature":STANDARD.encode(signature.to_bytes())});
        assert_eq!(verified(&data, &authority).unwrap()["groupId"], group);
        assert!(verified(&data, AUTHORITY).is_err());
        data["relayUrl"] = "https://changed.example.test".into();
        assert!(verified(&data, &authority).is_err());
        data["relayUrl"] = relay.into();
        data["accessKey"] = "3".repeat(64).into();
        data["pairingKey"] = "4".repeat(64).into();
        assert!(verified(&data, &authority).is_err());
        assert!(settings(&data, true).is_err());
        data["groupId"] = Value::Null;
        let clean = settings(&data, true).unwrap();
        assert_eq!(clean["groupId"], digest("3".repeat(64)));
        assert!(!clean.to_string().contains("Key"));
    }
}
