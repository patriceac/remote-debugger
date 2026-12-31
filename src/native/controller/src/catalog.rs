//! Catalog administration for the enrolled Windows controller.
#[path = "../../update-job/src/catalog/entry.rs"]
mod entry;
use super::{Controller, invalid, is_hex};
use base64::{Engine, engine::general_purpose::STANDARD};
pub use entry::{Entry, label};
use p256::{
    SecretKey,
    ecdsa::{Signature, SigningKey, VerifyingKey, signature::Signer},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

const CHUNK: usize = 1024 * 1024;

/// An administrator without a relay profile can still review local installers.
/// A revoked or unreadable profile must never fall back to offline access.
pub fn authorize(root: &Path) -> io::Result<Option<Controller>> {
    let denied = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Only an enrolled controller can discover or support another device.",
        )
    };
    if !root.is_absolute() {
        return Err(denied());
    }
    if root.join("internet.dpapi").try_exists()? {
        return Controller::open(root).map(Some).map_err(|_| denied());
    }
    if !super::is_admin(root) {
        return Err(denied());
    }
    Ok(None)
}

pub fn online(profile: Option<Controller>) -> io::Result<Controller> {
    profile.ok_or_else(|| io::Error::other("Private Windows maintenance is unavailable."))
}

pub fn list_command(
    profile: Option<Controller>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<serde_json::Value> {
    let entries: Vec<_> = online(profile)?
        .catalog_list(cancelled)?
        .into_iter()
        .map(Entry::for_cli)
        .collect();
    Ok(json!({"ok":true, "entries":entries}))
}

impl Entry {
    /// Validate a signed result returned by the nested application dialog.
    pub fn verify_signed(&self) -> io::Result<()> {
        self.verify(&entry::authority()?)
    }

    pub fn for_cli(mut self) -> Self {
        self.signature.clear();
        self
    }

    pub fn validate_candidate(&self) -> io::Result<()> {
        self.candidate_message().map(drop)
    }

    fn candidate_message(&self) -> io::Result<String> {
        if !self.signature.is_empty() {
            return Err(invalid(
                "Review the selected installer before uploading it.",
            ));
        }
        self.message()
    }
}

fn verified(
    data: &[u8],
    key: &VerifyingKey,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Vec<Entry>> {
    let entries: Vec<Entry> = serde_json::from_slice(data)?;
    for item in &entries {
        check(cancelled)?;
        item.verify(key)?;
    }
    Ok(entries)
}

impl Controller {
    fn catalog_request(
        &self,
        suffix: &str,
        body: Option<Vec<u8>>,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<bytes::Bytes> {
        self.maintenance_request(&format!("/catalog{suffix}"), body, cancelled)
    }

    pub fn catalog_list(&self, cancelled: &dyn Fn() -> bool) -> io::Result<Vec<Entry>> {
        let data = self.catalog_request("", None, cancelled)?;
        verified(&data, &entry::authority()?, cancelled)
    }

    pub fn catalog_remove(&self, id: &str, cancelled: &dyn Fn() -> bool) -> io::Result<()> {
        if !id
            .strip_prefix("app-")
            .is_some_and(|s| is_hex(s, 64) && !s.bytes().any(|b| b.is_ascii_uppercase()))
        {
            return Err(invalid("Invalid application ID."));
        }
        self.catalog_request(
            "/remove",
            Some(serde_json::to_vec(&json!({ "id": id }))?),
            cancelled,
        )?;
        Ok(())
    }

    pub fn catalog_add(
        &self,
        path: &Path,
        entry: Entry,
        cancelled: &dyn Fn() -> bool,
        progress: &dyn Fn(i32),
    ) -> io::Result<Entry> {
        upload(
            path,
            entry,
            cancelled,
            progress,
            || self.network.checked_key(),
            |suffix, body| {
                self.catalog_request(suffix, Some(body), cancelled)
                    .map(|_| ())
            },
        )
    }
}

fn check(cancelled: &dyn Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn upload(
    path: &Path,
    mut entry: Entry,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(i32),
    key: impl FnOnce() -> io::Result<SecretKey>,
    mut post: impl FnMut(&str, Vec<u8>) -> io::Result<()>,
) -> io::Result<Entry> {
    check(cancelled)?;
    if !path.is_absolute() {
        return Err(invalid(
            "Review the selected installer before uploading it.",
        ));
    }
    let message = entry.candidate_message()?;
    // Deny writes and replacement from the review check through the final commit.
    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    let changed = || invalid("The selected installer has changed. Review it again.");
    if !metadata.is_file()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || metadata.len() != u64::from(entry.size)
    {
        return Err(changed());
    }
    let size = entry.size as usize;
    let mut block = vec![0; CHUNK.min(size)];
    let mut hash = Sha256::new();
    for offset in (0..size).step_by(CHUNK) {
        check(cancelled)?;
        let bytes = &mut block[..CHUNK.min(size - offset)];
        file.read_exact(bytes)?;
        hash.update(bytes);
    }
    if format!("{:X}", hash.finalize()) != entry.sha256 {
        return Err(changed());
    }
    file.rewind()?;
    check(cancelled)?;
    let signature: Signature = SigningKey::from(key()?).sign(message.as_bytes());
    entry.signature = STANDARD.encode(signature.to_bytes());
    post("/start", serde_json::to_vec(&entry)?)?;
    for (index, offset) in (0..size).step_by(CHUNK).enumerate() {
        check(cancelled)?;
        let length = CHUNK.min(size - offset);
        file.read_exact(&mut block[..length])?;
        post(
            &format!("/{}/{index}", entry.sha256),
            serde_json::to_vec(&json!({ "data": STANDARD.encode(&block[..length]) }))?,
        )?;
        progress(((offset + length) as u64 * 99 / u64::from(entry.size)) as i32);
    }
    check(cancelled)?;
    post("/commit", serde_json::to_vec(&json!({ "id": entry.id }))?)?;
    progress(100);
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use entry::display_label;
    use std::{
        cell::{Cell, RefCell},
        fs,
    };

    fn candidate(hash: &str, size: usize) -> Entry {
        serde_json::from_value(json!({
            "id":format!("app-{}",hash.to_ascii_lowercase()), "name":"Test App", "version":"2.3.4-beta",
            "kind":"msi", "source":"winget", "wingetId":"Example.App",
            "publisher":"Vendor", "publisherSha256":"B".repeat(64), "sha256":hash,
            "size":size, "signature":""
        })).unwrap()
    }

    #[test]
    fn catalog_requires_valid_metadata_and_signatures_on_every_record() {
        let mut item = candidate(&"A".repeat(64), 42);
        let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
        let message = item.message().unwrap();
        assert_eq!(
            message,
            format!(
                "RemoteDebugger.Catalog.v1|app-{}|Test App|2.3.4-beta|msi|winget|Example.App|Vendor|{}|{}|42",
                "a".repeat(64),
                "B".repeat(64),
                "A".repeat(64)
            )
        );
        let signature: Signature = key.sign(message.as_bytes());
        item.signature = STANDARD.encode(signature.to_bytes());
        let row = serde_json::to_value(item).unwrap();
        let good = serde_json::to_vec(&[&row]).unwrap();
        let result = verified(&good, key.verifying_key(), &|| false).unwrap();
        assert_eq!(result[0].winget_id, "Example.App");
        assert!(!result[0].signature.is_empty());
        assert!(
            result
                .into_iter()
                .next()
                .unwrap()
                .for_cli()
                .signature
                .is_empty()
        );
        let mut changed = row.clone();
        changed["size"] = 43.into();
        assert!(
            verified(
                &serde_json::to_vec(&[row, changed]).unwrap(),
                key.verifying_key(),
                &|| false,
            )
            .is_err()
        );
        assert!(!display_label("App\u{202e}exe"));
        assert!(!display_label("Vendor|Other"));
    }

    #[test]
    fn upload_pins_reviewed_bytes_and_commits_after_the_last_partial_chunk() {
        let path = std::env::temp_dir().join(format!("rd-catalog-{}.tmp", uuid::Uuid::new_v4()));
        let mut bytes = vec![5; CHUNK + 1];
        let hash = format!("{:X}", Sha256::digest(&bytes));
        let reviewed = || candidate(&hash, CHUNK + 1);
        fs::write(&path, &bytes).unwrap();
        let key = SecretKey::from_slice(&[7; 32]).unwrap();
        let progress = RefCell::new(Vec::new());
        let mut routes = Vec::new();
        let mut received = Vec::new();
        upload(
            &path,
            reviewed(),
            &|| false,
            &|p| progress.borrow_mut().push(p),
            || Ok(key.clone()),
            |route, data| {
                assert!(File::options().write(true).open(&path).is_err());
                routes.push(route.to_owned());
                let body: serde_json::Value = serde_json::from_slice(&data)?;
                match route {
                    "/start" => serde_json::from_value::<Entry>(body)?
                        .verify(SigningKey::from(key.clone()).verifying_key())?,
                    "/commit" => assert_eq!(body["id"], reviewed().id),
                    _ => received.extend(STANDARD.decode(body["data"].as_str().unwrap()).unwrap()),
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            routes,
            [
                "/start",
                &format!("/{hash}/0"),
                &format!("/{hash}/1"),
                "/commit"
            ]
        );
        assert_eq!(received, bytes);
        assert_eq!(progress.into_inner(), [98, 99, 100]);

        let cancelled = Cell::new(false);
        let interrupted = upload(
            &path,
            reviewed(),
            &|| cancelled.get(),
            &|p| cancelled.set(p == 99),
            || Ok(key.clone()),
            |route, _| {
                assert_ne!(route, "/commit");
                Ok(())
            },
        );
        assert_eq!(
            interrupted.err().unwrap().kind(),
            io::ErrorKind::Interrupted
        );

        bytes[0] ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert!(
            upload(
                &path,
                reviewed(),
                &|| false,
                &|_| panic!(),
                || panic!(),
                |_, _| panic!()
            )
            .is_err()
        );
        fs::remove_file(path).unwrap();
    }
}
