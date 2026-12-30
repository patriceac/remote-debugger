//! Signed Solitaire releases. The worker verifies the maintenance order separately.
use crate::{MaintenanceOrder, Publisher, digest_id, order::numbered, require, version};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::io;

pub const PUBLISHER: &str = "8B2FC588CD2677573D05D5DD59408D25DD1587232559FED51C5C1FFBB5557FB0";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserPackage {
    pub product: String,
    pub version: String,
    pub sha256: String,
    pub size: u64,
    pub game_sha256: String,
    pub launcher_sha256: String,
    pub certificate: String,
    pub signature: String,
}

impl UserPackage {
    pub fn parse(bytes: &[u8], order: Option<&MaintenanceOrder>) -> io::Result<Self> {
        require((1..=16384).contains(&bytes.len()))?;
        let package: Self =
            serde_json::from_slice(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        let message = package.canonical(order)?;
        let decode = |value: &str| {
            STANDARD
                .decode(value)
                .map_err(|_| io::ErrorKind::InvalidData)
        };
        Publisher::from_pinned_der(&decode(&package.certificate)?, PUBLISHER)?
            .verify_manifest(message.as_bytes(), &decode(&package.signature)?)?;
        Ok(package)
    }

    fn canonical(&self, order: Option<&MaintenanceOrder>) -> io::Result<String> {
        require(
            self.product == "solitaire-collection"
                && numbered(&self.version)
                && version(&self.version)? >= [1, 4, 0, 0]
                && (1..=512 * 1024 * 1024).contains(&self.size)
                && digest_id(&self.sha256)
                && digest_id(&self.game_sha256)
                && digest_id(&self.launcher_sha256)
                && (1..=8192).contains(&self.certificate.len())
                && (1..=1024).contains(&self.signature.len()),
        )?;
        if let Some(order) = order {
            require(
                order.is_software()
                    && self.product == order.package_id
                    && self.version == order.version
                    && self.sha256 == order.sha256,
            )?;
        }
        Ok(format!(
            "RemoteDebugger.Software.v1|{}|{}|{}|{}|{}|{}",
            self.product,
            self.version,
            self.sha256,
            self.size,
            self.game_sha256,
            self.launcher_sha256,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_binds_both_images_and_rejects_an_unpinned_certificate() {
        let mut package: UserPackage = serde_json::from_value(serde_json::json!({
            "product": "solitaire-collection", "version": "1.4.0", "size": 1,
            "sha256": "A".repeat(64), "gameSha256": "B".repeat(64), "launcherSha256": "C".repeat(64),
            "certificate": "AA==", "signature": "AA=="
        })).unwrap();
        assert_eq!(
            package.canonical(None).unwrap(),
            format!(
                "RemoteDebugger.Software.v1|solitaire-collection|1.4.0|{}|1|{}|{}",
                "A".repeat(64),
                "B".repeat(64),
                "C".repeat(64)
            )
        );
        assert!(UserPackage::parse(&serde_json::to_vec(&package).unwrap(), None).is_err());
        assert!(
            UserPackage::parse(b"{", None).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData)
        );
        package.version = "1.3.9".into();
        assert!(package.canonical(None).is_err());
    }
}
