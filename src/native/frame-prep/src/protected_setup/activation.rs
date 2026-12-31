//! The UI worker authenticates and publishes a single, locked setup file.
//! Plaintext keys never enter the application event loop or a JSON reply.
use super::{Deserialize, Engine, STANDARD, Validated, validate};
use argon2::{Algorithm, Argon2, Params, Version};
use rd_controller::Controller;
use rd_update_job::durable;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FileDispositionInfo, SetFileInformationByHandle,
};
use zeroize::{Zeroize, Zeroizing};

use super::FORMAT;
const RECOVERY: &str = "RemoteDebugger.AdminRecovery.v1";
const ADMIN: &str = "admin.pending.rdadmin";
const PENDING: &str = "internet.pending.rdrelay";
const PROTECTED: &str = "RemoteDebugger-Protected.rdrelay";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recovery {
    kind: String,
    private_key: String,
    settings: Value,
}

impl Drop for Recovery {
    fn drop(&mut self) {
        self.private_key.zeroize();
        clear_legacy(&mut self.settings);
    }
}

fn clear_legacy(settings: &mut Value) {
    for name in ["accessKey", "pairingKey"] {
        if let Some(Value::String(secret)) = settings.get_mut(name) {
            secret.zeroize();
        }
    }
}

fn key(password: &[u8], salt: &[u8]) -> Option<LessSafeKey> {
    let params = Params::new(65536, 3, 1, Some(32)).ok()?;
    let mut secret = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password, salt, &mut *secret)
        .ok()?;
    Some(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &*secret).ok()?,
    ))
}

fn decrypt(mut data: Validated, password: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    if !(1..=1024).contains(&std::str::from_utf8(password).ok()?.encode_utf16().count()) {
        return None;
    }
    data.body.extend_from_slice(&data.tag);
    let mut body = Zeroizing::new(data.body);
    let len = key(password, &data.salt)?
        .open_in_place(
            Nonce::try_assume_unique_for_key(&data.nonce).ok()?,
            Aad::from(format!("{FORMAT}|{}", data.profile_id).as_bytes()),
            &mut body,
        )
        .ok()?
        .len();
    body.truncate(len);
    Some(body)
}

struct Pending {
    file: File,
    bytes: Vec<u8>,
}

impl Pending {
    fn open(root: &Path, name: &str) -> io::Result<Self> {
        let path = root.join(name);
        durable::safe(&path)?;
        let file = File::options()
            .access_mode(FILE_GENERIC_READ | if name == PROTECTED { 0 } else { DELETE })
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut bytes = vec![];
        (&file).take(16_385).read_to_end(&mut bytes)?;
        Ok(Self { file, bytes })
    }

    fn consume(self) -> io::Result<()> {
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // Delete only the exact pending envelope authenticated by this worker.
        let deleted = unsafe {
            SetFileInformationByHandle(
                self.file.as_raw_handle(),
                FileDispositionInfo,
                std::ptr::addr_of!(disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if deleted == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub(crate) enum Setup {
    Administrator,
    Network,
    Reactivate,
}

fn removed(root: &Path, profile: &str) -> io::Result<bool> {
    if !super::profile(profile) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let marker = root.join(format!("removed-{}.dpapi", profile.to_ascii_lowercase()));
    durable::safe(&marker)?;
    marker.try_exists()
}

pub(crate) fn network_setup(root: &Path) -> io::Result<Option<Setup>> {
    if root.join(PENDING).try_exists()? {
        return Ok(Some(Setup::Network));
    }
    if root.join(PROTECTED).try_exists()?
        && let Some(settings) = Controller::network_settings(root)?
        && removed(
            root,
            settings["securityId"]
                .as_str()
                .ok_or(io::ErrorKind::InvalidData)?,
        )?
    {
        return Ok(Some(Setup::Reactivate));
    }
    Ok(None)
}

fn publish_admin(root: &Path, plain: &[u8]) -> io::Result<()> {
    let item = serde_json::from_slice::<Recovery>(plain)?;
    if item.kind != RECOVERY || rd_controller::is_admin(root) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let key = Zeroizing::new(
        STANDARD
            .decode(&item.private_key)
            .map_err(|_| io::ErrorKind::InvalidData)?,
    );
    rd_controller::checked_authority(&key, rd_controller::AUTHORITY)?;
    let protected = rd_controller::protect_data(&key, &[], true, false)?;
    let mut completed = None;
    if !item.settings.is_null() {
        if let Some(id) = item.settings["securityId"].as_str()
            && root.join(PENDING).try_exists()?
        {
            let other = Pending::open(root, PENDING)?;
            if super::validated_profile(&other.bytes).ok_or(io::ErrorKind::InvalidData)? == id {
                completed = Some(other);
            }
        }
        Controller::save_network_settings(root, &item.settings)?;
        // A newly restored controller starts with incoming support off, so
        // no receiver startup will create the identity needed to open it.
        Controller::ensure_identity(root)?;
    }
    // A new controller never inherits a legacy opt-in to incoming support.
    durable::save(&root.join("support-enabled.json"), br#"{"Enabled":false}"#)?;
    durable::save(&root.join("update-admin.dpapi"), &protected)?;
    if !rd_controller::is_admin(root) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if let Some(other) = completed {
        other.consume()?;
    }
    Ok(())
}

pub(crate) fn activate(root: &Path, setup: Setup, password: &[u8]) -> io::Result<()> {
    let name = match setup {
        Setup::Administrator => ADMIN,
        Setup::Network => PENDING,
        Setup::Reactivate => PROTECTED,
    };
    let pending = Pending::open(root, name)?;
    let data = validate(&pending.bytes).ok_or(io::ErrorKind::InvalidData)?;
    let id = data.profile_id.clone();
    let plain = decrypt(data, password).ok_or(io::ErrorKind::PermissionDenied)?;
    if setup == Setup::Administrator {
        publish_admin(root, &plain)?;
    } else {
        let mut settings: Value = serde_json::from_slice(&plain)?;
        let result = (|| {
            if settings["securityId"] != id
                || (setup == Setup::Reactivate
                    && (!removed(root, &id)?
                        || Controller::network_settings(root)?
                            .is_none_or(|s| s["securityId"] != id)))
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Controller::save_network_settings(root, &settings)
        })();
        clear_legacy(&mut settings);
        result?;
        if setup == Setup::Network {
            durable::save(&root.join(PROTECTED), &pending.bytes)?;
        }
        Controller::reactivate(root, Some(&id), &|| false)?;
        Controller::ensure_identity(root)?;
    }
    if setup != Setup::Reactivate {
        pending.consume()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::Envelope;
    use super::*;
    use ring::rand::{SecureRandom, SystemRandom};

    fn seal(plain: &[u8], password: &[u8], id: &str) -> Option<Envelope> {
        let rng = SystemRandom::new();
        let mut salt = [0; 16];
        let mut nonce = [0; 12];
        rng.fill(&mut salt).ok()?;
        rng.fill(&mut nonce).ok()?;
        let mut cipher = Zeroizing::new(plain.to_vec());
        let tag = key(password, &salt)?
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(format!("{FORMAT}|{id}").as_bytes()),
                &mut cipher,
            )
            .ok()?;
        Some(Envelope {
            format: FORMAT.into(),
            profile_id: id.into(),
            salt: STANDARD.encode(salt),
            nonce: STANDARD.encode(nonce),
            ciphertext: STANDARD.encode(&*cipher),
            tag: STANDARD.encode(tag),
        })
    }

    #[test]
    fn v1_setup_stays_bound_to_the_authenticated_profile() {
        let id = "1".repeat(32);
        let plaintext = b"synthetic configuration";
        let password = b"local fixture passphrase";
        let mut sealed = seal(plaintext, password, &id).unwrap();
        let data = validate(&serde_json::to_vec(&sealed).unwrap()).unwrap();
        assert_eq!(&**decrypt(data, password).unwrap(), plaintext);
        sealed.profile_id = "2".repeat(32);
        let changed = validate(&serde_json::to_vec(&sealed).unwrap()).unwrap();
        assert!(decrypt(changed, password).is_none());
    }

    #[test]
    fn invalid_pending_setup_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (setup, name) in [(Setup::Administrator, ADMIN), (Setup::Network, PENDING)] {
            let path = root.join(name);
            std::fs::write(&path, b"{}").unwrap();
            assert!(activate(root, setup, b"fixture").is_err());
            assert_eq!(std::fs::read(path).unwrap(), b"{}");
        }
        assert!(!root.join("update-admin.dpapi").exists());
        assert!(!root.join("internet.dpapi").exists());
    }
}
