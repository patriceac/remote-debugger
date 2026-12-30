//! The updater and the maintenance controller trust the same Windows release.
use crate::{Publisher, digest_id, durable, require, version};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Debug, Deserialize, Serialize)]
pub struct WindowsManifest {
    pub product: String,
    pub version: String,
    pub sha256: String,
    pub size: usize,
    pub signature: String,
}

impl WindowsManifest {
    pub const MAX_BYTES: usize = 4096;
    pub const CHUNK_SIZE: usize = 16 * 1024 * 1024;

    pub fn parse(raw: &[u8], publisher: &Publisher) -> io::Result<Self> {
        require(raw.len() <= Self::MAX_BYTES)?;
        let item: Self = durable::decode(raw)?;
        let v = version(&item.version)?;
        require(
            item.product == "RemoteDebugger.Windows.v1"
                && item.version == format!("{}.{}.{}", v[0], v[1], v[2])
                && digest_id(&item.sha256)
                && (1..=32 * Self::CHUNK_SIZE).contains(&item.size)
                && (1..=1024).contains(&item.signature.len()),
        )?;
        let message = format!(
            "{}|{}|{}|{}",
            item.product, item.version, item.sha256, item.size
        );
        let sig = STANDARD
            .decode(&item.signature)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        publisher.verify_manifest(message.as_bytes(), &sig)?;
        Ok(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::Path;

    #[test]
    #[ignore = "requires local signed RD build and the Windows release manifest"]
    fn saved_release_manifest_has_a_valid_signature_and_fails_after_a_change() {
        let path = std::env::var_os("RD_TEST_SIGNED_IMAGE").unwrap();
        let publisher = Publisher::inspect(Path::new(&path)).unwrap();
        let path = std::env::var_os("RD_TEST_MANIFEST").unwrap();
        let bytes = std::fs::read(path).unwrap();
        WindowsManifest::parse(&bytes, &publisher).unwrap();
        for (k, v) in [
            ("product", json!("other")),
            ("version", json!("0.00.1")),
            ("sha256", json!("F".repeat(64))),
            ("size", json!(32 * WindowsManifest::CHUNK_SIZE + 1)),
            ("size", json!(1)),
        ] {
            let mut data: Value = durable::decode(&bytes).unwrap();
            data[k] = v;
            assert!(
                WindowsManifest::parse(&serde_json::to_vec(&data).unwrap(), &publisher).is_err()
            );
        }
    }
}
