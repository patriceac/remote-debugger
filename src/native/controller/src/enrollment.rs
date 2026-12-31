//! Same current-user DPAPI profile and controller authority as the shipped client.
//! The authority stays local. Phone enrollment is a separate, explicit operation.
use super::{denied, digest, invalid, is_hex};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::Uri;
use p256::{
    SecretKey,
    ecdsa::{Signature, SigningKey, signature::Signer},
    pkcs8::{DecodePrivateKey, EncodePublicKey},
};
use rd_device_proof::Identity;
use serde::Deserialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::LocalFree, Security::Cryptography::*,
    Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
};
use zeroize::{Zeroize, Zeroizing};

mod platform;

/// Public key from MaintenanceAuthority; no enrollment credentials ship here.
const AUTHORITY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";

pub(super) fn binary() -> io::Result<&'static str> {
    use sha2::{Digest, Sha256};
    static IMAGE: OnceLock<String> = OnceLock::new();
    if let Some(value) = IMAGE.get() {
        return Ok(value);
    }
    let mut image = File::open(std::env::current_exe()?)?;
    let mut hasher = Sha256::new();
    io::copy(&mut image, &mut hasher)?;
    Ok(IMAGE.get_or_init(|| format!("{:X}", hasher.finalize())))
}

fn dpapi(input: &[u8], encrypt: bool) -> io::Result<Zeroizing<Vec<u8>>> {
    protect_data(input, &[], encrypt, false)
}

/// DPAPI keeps the same scope and optional entropy as the Windows host.
pub fn protect_data(
    input: &[u8],
    entropy: &[u8],
    encrypt: bool,
    machine: bool,
) -> io::Result<Zeroizing<Vec<u8>>> {
    let source = CRYPT_INTEGER_BLOB {
        cbData: input
            .len()
            .try_into()
            .map_err(|_| invalid("DPAPI input too large."))?,
        pbData: input.as_ptr().cast_mut(),
    };
    let extra = CRYPT_INTEGER_BLOB {
        cbData: entropy
            .len()
            .try_into()
            .map_err(|_| invalid("DPAPI entropy too large."))?,
        pbData: entropy.as_ptr().cast_mut(),
    };
    let binding = if entropy.is_empty() { null() } else { &extra };
    let flags = CRYPTPROTECT_UI_FORBIDDEN
        | if machine {
            CRYPTPROTECT_LOCAL_MACHINE
        } else {
            0
        };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI borrows the input only for the lifetime of this call. On success
    // it returns one LocalAlloc buffer, which is erased before it is released.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&source, null(), binding, null(), null(), flags, &mut out)
        } else {
            CryptUnprotectData(
                &source,
                null_mut(),
                binding,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if out.pbData.is_null() {
            return Err(invalid("Empty profile file."));
        }
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let value = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        LocalFree(out.pbData.cast());
        Ok(value)
    }
}

pub fn read(path: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    unprotect(&file)
}

pub(super) fn unprotect(file: &File) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut data = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut data)?;
    if data.is_empty() || data.len() > 1024 * 1024 {
        return Err(invalid("Invalid profile file length."));
    }
    dpapi(&data, false)
}

// The public fleet store is separate from the grant and resume stores.
pub(super) fn save(root: &Path, name: &str, data: &mut [u8]) -> io::Result<()> {
    if !matches!(
        name,
        "devices.dpapi"
            | "selected-device.dpapi"
            | "device-cursor-names.dpapi"
            | "device-wan-addresses.dpapi"
            | "device-wake-settings.dpapi"
    ) {
        return Err(denied());
    }
    save_protected(root, name, data, false)
}

pub(super) fn save_grant(root: &Path, data: &mut [u8]) -> io::Result<()> {
    save_protected(root, "controller.connection", data, true)
}

pub(super) fn save_upload(root: &Path, key: &str, data: &mut [u8]) -> io::Result<()> {
    if !is_hex(key, 64) {
        return Err(denied());
    }
    save_protected(&root.join("uploads"), &format!("{key}.state"), data, false)
}

fn save_protected(root: &Path, name: &str, data: &mut [u8], exclusive: bool) -> io::Result<()> {
    let payload = dpapi(data, true)?;
    let temp = root.join(format!("{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut f = File::create_new(&temp)?;
    let result = (|| {
        f.write_all(&payload)?;
        f.sync_all()?;
        drop(f);
        if exclusive {
            // Same-directory hard link makes the complete encrypted record
            // visible atomically, and cannot replace another user's grant.
            fs::hard_link(&temp, root.join(name))?;
            let _ = fs::remove_file(&temp);
            Ok(())
        } else {
            fs::rename(&temp, root.join(name))
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Internet {
    security_id: String,
    group_id: String,
    relay_url: String,
    access_key: Option<serde::de::IgnoredAny>,
    pairing_key: Option<serde::de::IgnoredAny>,
}

impl Internet {
    fn marker(&self, root: &Path) -> PathBuf {
        root.join(format!(
            "removed-{}.dpapi",
            self.security_id.to_ascii_lowercase()
        ))
    }

    fn origin(&self) -> io::Result<Uri> {
        let url: Uri = self
            .relay_url
            .parse()
            .map_err(|_| invalid("Invalid private relay origin."))?;
        if !is_hex(&self.security_id, 32)
            || !is_hex(&self.group_id, 64)
            || self.access_key.is_some()
            || self.pairing_key.is_some()
            || url.scheme_str() != Some("https")
            || url.host().is_none()
            || url.authority().is_none_or(|a| a.as_str().contains('@'))
            || url.query().is_some()
            || url.path() != "/"
            || self.relay_url.contains('#')
        {
            return Err(invalid("Invalid private profile."));
        }
        Ok(url)
    }
}

pub(super) struct Enrollment {
    pub root: PathBuf,
    pub identity: Option<Identity>,
    pub origin: Uri,
    pub relay_url: String,
    pub group_id: String,
    marker: PathBuf,
    settings_hash: String,
    identity_hash: String,
}

pub fn device_fingerprint(root: &Path) -> io::Result<String> {
    if !root.is_absolute() {
        return Err(denied());
    }
    let bytes = read(&root.join("identity.pfx.dpapi"))?;
    Ok(Identity::from_pfx(&bytes)?.fingerprint().to_owned())
}

pub fn is_admin(root: &Path) -> bool {
    root.is_absolute() && controller_key(root).is_ok()
}

fn controller_key(root: &Path) -> io::Result<SecretKey> {
    let bytes = read(&root.join("update-admin.dpapi"))?;
    checked_authority(&bytes, AUTHORITY)
}

pub fn checked_authority(bytes: &[u8], trusted: &str) -> io::Result<SecretKey> {
    let key = SecretKey::from_pkcs8_der(bytes).map_err(|_| denied())?;
    let public = key.public_key().to_public_key_der().map_err(|_| denied())?;
    if STANDARD.encode(public.as_bytes()) != trusted {
        return Err(denied());
    }
    Ok(key)
}

pub fn admin_message(nonce: &str, target: &str, operation: &str, hash: &str) -> io::Result<String> {
    if !matches!(
        operation,
        "admin.inspect"
            | "admin.connect"
            | "admin.wake"
            | "admin.checkNow"
            | "update.begin"
            | "updater.checkNow"
            | "support.discover"
            | "support.relay"
            | "setup.network"
    ) || ![nonce, target, hash].into_iter().all(|v| is_hex(v, 64))
    {
        return Err(denied());
    }
    Ok(format!(
        "RemoteDebugger.UpdateAdmin.v1|{}|{}|{operation}|{}",
        nonce.to_ascii_uppercase(),
        target.to_ascii_uppercase(),
        hash.to_ascii_uppercase()
    ))
}

impl Enrollment {
    // Only the interactive desktop can opt into code-based LAN pairing.
    // A bad private profile, a dangling link or a revocation marker is never
    // a reason to reinterpret a private controller as a LAN controller.
    pub fn desktop(root: &Path) -> io::Result<Self> {
        if !root.is_absolute() {
            return Err(denied());
        }
        match fs::symlink_metadata(root.join("internet.dpapi")) {
            Ok(_) => return Self::open(root),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let this = Self {
            root: root.into(),
            identity: None,
            origin: Uri::default(),
            relay_url: String::new(),
            group_id: String::new(),
            marker: root.join("internet.dpapi"),
            settings_hash: String::new(),
            identity_hash: String::new(),
        };
        this.key()?;
        Ok(this)
    }

    pub fn lan_only(&self) -> bool {
        self.identity.is_none()
    }

    pub fn fingerprint(&self) -> &str {
        self.identity.as_ref().map_or("", Identity::fingerprint)
    }

    pub fn open(root: &Path) -> io::Result<Self> {
        if !root.is_absolute() {
            return Err(invalid("An absolute RD profile path is required."));
        }
        let settings = read(&root.join("internet.dpapi"))?;
        let config: Internet = serde_json::from_slice(&settings)
            .map_err(|_| invalid("Invalid private relay settings."))?;
        let origin = config.origin()?;
        let marker = config.marker(root);
        if marker.try_exists()? {
            return Err(denied());
        }
        let pfx = read(&root.join("identity.pfx.dpapi"))?;
        let this = Self {
            root: root.into(),
            identity: Some(Identity::from_pfx(&pfx)?),
            origin,
            relay_url: config.relay_url,
            group_id: config.group_id.to_ascii_uppercase(),
            marker,
            settings_hash: digest(&settings),
            identity_hash: digest(&pfx),
        };
        this.key()?;
        Ok(this)
    }

    /// Check the current key each time, including on established streams.
    pub fn key(&self) -> io::Result<SecretKey> {
        if self.lan_only() {
            if !matches!(fs::symlink_metadata(&self.marker), Err(e) if e.kind() == io::ErrorKind::NotFound)
            {
                return Err(denied());
            }
            for entry in fs::read_dir(&self.root)? {
                let name = entry?.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with("removed-") && name.ends_with(".dpapi") {
                    return Err(denied());
                }
            }
            return controller_key(&self.root);
        }
        if self.marker.try_exists()?
            || digest(read(&self.root.join("internet.dpapi"))?) != self.settings_hash
            || digest(read(&self.root.join("identity.pfx.dpapi"))?) != self.identity_hash
        {
            return Err(denied());
        }
        controller_key(&self.root)
    }

    pub fn sign(
        &self,
        nonce: &str,
        target: &str,
        operation: &str,
        hash: &str,
    ) -> io::Result<String> {
        if self.lan_only() && operation != "support.discover" {
            return Err(denied());
        }
        if !matches!(
            operation,
            "support.discover" | "support.relay" | "admin.inspect"
        ) {
            return Err(denied());
        }
        let message = admin_message(nonce, target, operation, hash)?;
        let signature: Signature = SigningKey::from(self.key()?).sign(message.as_bytes());
        Ok(STANDARD.encode(signature.to_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_origins_are_https_only_and_never_receive_paths_or_userinfo() {
        for (url, good) in [
            ("https://example.test/", true),
            ("https://example.test:4443", true),
            ("https://a@example.test", false),
            ("https://example.test/other", false),
            ("http://example.test/", false),
            ("https://example.test/?x", false),
        ] {
            let item = Internet {
                security_id: "c".repeat(32),
                group_id: "A".repeat(64),
                relay_url: url.into(),
                access_key: None,
                pairing_key: None,
            };
            assert_eq!(item.origin().is_ok(), good, "{url}");
        }
    }

    #[test]
    fn current_user_profile_round_trip_without_live_settings() {
        let bytes = vec![1u8, 2, 3];
        let protected = dpapi(&bytes, true).unwrap();
        assert_ne!(*protected, bytes);
        assert_eq!(*dpapi(&protected, false).unwrap(), bytes);
    }
}
