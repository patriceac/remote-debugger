//! The desktop's authenticated profile is re-sealed under the service account.
//! A partial or revoked snapshot can never enable a receiver.
use super::{DENIED, INVALID};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_controller::{Controller, protect_data, read_protected};
use rd_device_proof::Identity;
use rd_update_job::{durable, security};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const PROFILE: &str = "profile.dpapi";
const DEVICE: &str = "identity.pfx.dpapi";
const INVITATION: &str = "internet-invitation.dpapi";

#[derive(PartialEq, Eq)]
pub(super) struct Binding {
    marker: PathBuf,
    fingerprint: String,
    support_id: String,
    digest: [u8; 32],
}

impl Binding {
    pub fn enabled(&self) -> bool {
        // A dangling reparse point is still a revocation marker.
        matches!(self.marker.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
    }

    pub fn accepts(&self, body: &[u8]) -> bool {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Delivery<'a> {
            fingerprint: &'a str,
            support_id: &'a str,
        }
        body.len() <= 4096
            && serde_json::from_slice::<Delivery>(body)
                .is_ok_and(|d| d.fingerprint == self.fingerprint && d.support_id == self.support_id)
    }
}

pub(super) struct Profile {
    pub binding: Option<Binding>,
    encoded: Zeroizing<Vec<u8>>,
    certificate: Zeroizing<Vec<u8>>,
    invitation: Zeroizing<Vec<u8>>,
    internet: Value,
}

fn field<'a>(input: &'a Value, key: &str) -> io::Result<&'a str> {
    input[key].as_str().ok_or(INVALID.into())
}

fn decode(text: &str, max: usize) -> io::Result<Zeroizing<Vec<u8>>> {
    if text.is_empty() || text.len() > max.div_ceil(3) * 4 {
        return Err(INVALID.into());
    }
    let bytes = Zeroizing::new(STANDARD.decode(text).map_err(|_| INVALID)?);
    if bytes.is_empty() || bytes.len() > max {
        return Err(INVALID.into());
    }
    Ok(bytes)
}

fn invitation_id(data: &[u8]) -> io::Result<String> {
    #[derive(Deserialize)]
    struct Invitation<'a> {
        id: &'a str,
        key: &'a str,
    }
    let invitation: Invitation = serde_json::from_slice(data)?;
    if invitation.key.len() != 64 || !invitation.key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(INVALID.into());
    }
    rd_controller::display_id(invitation.id)
}

fn save(root: &Path, file: &str, clear: &[u8]) -> io::Result<()> {
    durable::save(&root.join(file), &protect_data(clear, &[], true, false)?)
}

impl Profile {
    pub fn parse(root: &Path, sid: &str, desktop: &Path, data: &Value) -> io::Result<Self> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Snapshot<'a> {
            enabled: bool,
            registered_user_sid: &'a str,
            desktop_root: &'a str,
            internet: &'a Value,
            certificate: Option<&'a str>,
            invitation: Option<&'a str>,
        }
        let enabled = data["enabled"].as_bool().ok_or(INVALID)?;
        let mut snapshot = Snapshot {
            enabled,
            registered_user_sid: sid,
            desktop_root: "",
            internet: &Value::Null,
            certificate: None,
            invitation: None,
        };
        if !enabled {
            return Ok(Self {
                binding: None,
                encoded: Zeroizing::new(serde_json::to_vec(&snapshot)?),
                certificate: Zeroizing::default(),
                invitation: Zeroizing::default(),
                internet: Value::Null,
            });
        }
        let supplied = Path::new(field(data, "desktopRoot")?);
        if !desktop.is_absolute()
            || !supplied
                .as_os_str()
                .eq_ignore_ascii_case(desktop.as_os_str())
        {
            return Err(DENIED.into());
        }
        let internet = Controller::public_network_settings(&data["internet"])?;
        let marker = root.join(format!(
            "removed-{}.dpapi",
            field(&internet, "securityId")?.to_ascii_lowercase()
        ));
        let cert = field(data, "certificate")?;
        let invite = field(data, "invitation")?;
        let certificate = decode(cert, 16384)?;
        let invitation = decode(invite, 2048)?;
        let support_id = invitation_id(&invitation)?;
        let fingerprint = Identity::from_pfx(&certificate)?.fingerprint().to_owned();
        snapshot.desktop_root = desktop.to_str().ok_or(INVALID)?;
        snapshot.internet = &internet;
        snapshot.certificate = Some(cert);
        snapshot.invitation = Some(invite);
        let encoded = Zeroizing::new(serde_json::to_vec(&snapshot)?);
        let digest = ring::digest::digest(&ring::digest::SHA256, &encoded)
            .as_ref()
            .try_into()
            .map_err(|_| INVALID)?;
        Ok(Self {
            binding: Some(Binding {
                marker,
                fingerprint,
                support_id,
                digest,
            }),
            encoded,
            certificate,
            invitation,
            internet,
        })
    }

    pub fn load(
        root: &Path,
        sid: &str,
        desktop: &Path,
        commit: bool,
    ) -> io::Result<Option<Binding>> {
        let path = root.join(PROFILE);
        durable::safe(&path)?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let mut data: Value = serde_json::from_slice(&read_protected(&path)?)?;
        if data["registeredUserSid"] != sid {
            return Err(DENIED.into());
        }
        let profile = Self::parse(root, sid, desktop, &data);
        for key in ["certificate", "invitation"] {
            if let Some(Value::String(value)) = data.get_mut(key) {
                zeroize::Zeroize::zeroize(value);
            }
        }
        let profile = profile?;
        if profile.binding.is_some() {
            for file in [DEVICE, INVITATION, "internet.dpapi"] {
                durable::safe(&root.join(file))?;
            }
            if *read_protected(&root.join(DEVICE))? != *profile.certificate
                || *read_protected(&root.join(INVITATION))? != *profile.invitation
                || Controller::network_settings(root)?.as_ref() != Some(&profile.internet)
            {
                return Err(DENIED.into());
            }
            if commit {
                Controller::finalize_profile(root)?;
                if data["internet"] != profile.internet {
                    save(root, PROFILE, &profile.encoded)?;
                }
            }
        }
        Ok(profile.binding)
    }

    pub fn store(self, root: &Path) -> io::Result<Option<Binding>> {
        security::secure_directory(root, None)?;
        if let Some(binding) = &self.binding {
            if !binding.enabled() {
                return Err(DENIED.into());
            }
            save(root, DEVICE, &self.certificate)?;
            save(root, INVITATION, &self.invitation)?;
            Controller::save_network_settings(root, &self.internet)?;
        }
        // Publish the commit record last. Both the service and standby compare
        // all four records before trusting any enabled profile.
        save(root, PROFILE, &self.encoded)?;
        Ok(self.binding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn caller_cannot_override_the_registered_profile_or_replay_a_delivery() {
        let root = Path::new(r"C:\rd-test\Unattended");
        let desktop = Path::new(r"C:\Users\test\AppData\Local\RemoteDebugger");
        let disabled =
            json!({"enabled":false,"registeredUserSid":"unexpected","certificate":"discard"});
        let profile = Profile::parse(root, "registered", desktop, &disabled).unwrap();
        let data: Value = serde_json::from_slice(&profile.encoded).unwrap();
        assert_eq!(data["registeredUserSid"], "registered");
        assert!(data["certificate"].is_null() && profile.binding.is_none());
        let bad = json!({"enabled":true,"desktopRoot":r"C:\other"});
        assert!(Profile::parse(root, "registered", desktop, &bad).is_err());
        let b = Binding {
            marker: root.into(),
            fingerprint: "F".into(),
            support_id: "A".into(),
            digest: [0; 32],
        };
        assert!(!b.accepts(br#"{"fingerprint":"F","supportId":"B"}"#));
        assert!(b.accepts(br#"{"fingerprint":"F","supportId":"A"}"#));
    }
}
