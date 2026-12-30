//! The recipient verifies each maintenance order independently of HTTPS and
//! checks the signed device, account, product, release and validity window.
use crate::{digest_id, require, version};
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::{
    ecdsa::{
        Signature, SigningKey, VerifyingKey,
        signature::{Signer, Verifier},
    },
    pkcs8::DecodePublicKey,
};
use serde::{Deserialize, Serialize};
use std::io;
use time::OffsetDateTime;

// Public maintenance authority from RemoteDebugger.Core/MaintenanceOrder.cs.
const AUTHORITY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceOrder {
    pub id: String,
    pub actor: String,
    pub target: String,
    pub operation: String,
    pub package_id: String,
    pub version: String,
    pub sha256: String,
    pub account: String,
    pub issued: i64,
    pub expires: i64,
    pub signature: String,
}

pub(crate) fn numbered(value: &str) -> bool {
    version(value).is_ok_and(|v| {
        v.iter().all(|n| *n <= 99999) && value == format!("{}.{}.{}", v[0], v[1], v[2])
    })
}

fn label(value: &str) -> bool {
    (1..=48).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

impl MaintenanceOrder {
    pub const MAX_AGE: i64 = 7 * 86400;

    pub fn is_software(&self) -> bool {
        self.operation == "install"
    }

    fn canonical(&self) -> io::Result<String> {
        require(
            self.id.len() == 32
                && self
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                && digest_id(&self.actor)
                && digest_id(&self.target)
                && digest_id(&self.sha256)
                && self.issued > 0
                && self.expires > self.issued
                && self.expires - self.issued <= Self::MAX_AGE,
        )?;
        if self.is_software() {
            require(
                digest_id(&self.account)
                    && ((self.package_id == "solitaire-collection" && numbered(&self.version))
                        || (self.package_id
                            == format!("app-{}", self.sha256.to_ascii_lowercase())
                            && label(&self.version))),
            )?;
        } else {
            require(
                matches!(self.operation.as_str(), "repair" | "rollback")
                    && self.package_id == "remote-debugger"
                    && self.account == "-"
                    && numbered(&self.version),
            )?;
        }
        Ok(format!(
            "RemoteDebugger.Maintenance.v1|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.id,
            self.actor,
            self.target,
            self.operation,
            self.package_id,
            self.version,
            self.sha256,
            self.account,
            self.issued,
            self.expires
        ))
    }

    /// Validate and sign exactly the record checked by the enrolled updater.
    pub fn sign(mut self, key: &SigningKey) -> io::Result<Self> {
        require(self.signature.is_empty())?;
        let signature: Signature = key.sign(self.canonical()?.as_bytes());
        self.signature = STANDARD.encode(signature.to_bytes());
        Ok(self)
    }

    /// Check the production administrator signature, exact enrolled target and expiry.
    /// The caller must additionally match the account for a software order.
    pub fn verify(&self, target: &str, now: OffsetDateTime) -> io::Result<()> {
        let der = STANDARD
            .decode(AUTHORITY)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        let key =
            VerifyingKey::from_public_key_der(&der).map_err(|_| io::ErrorKind::InvalidData)?;
        self.verify_with(&key, target, now)
    }

    fn verify_with(&self, key: &VerifyingKey, target: &str, now: OffsetDateTime) -> io::Result<()> {
        let time = now.unix_timestamp();
        if self.target != target
            || self.issued > time + 120
            || self.expires <= time
            || self.signature.len() != 88
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let bytes = STANDARD
            .decode(&self.signature)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        let signature = Signature::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        key.verify(self.canonical()?.as_bytes(), &signature)
            .map_err(|_| io::ErrorKind::PermissionDenied.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_order_is_bound_to_exact_target_expiry_action_and_authority() {
        let key = SigningKey::from_bytes(&[11; 32].into()).unwrap();
        let now = OffsetDateTime::now_utc();
        let target = "A".repeat(64);
        let mut order = MaintenanceOrder {
            id: "f".repeat(32),
            actor: "B".repeat(64),
            target: target.clone(),
            operation: "repair".into(),
            package_id: "remote-debugger".into(),
            version: "0.12.6".into(),
            sha256: "C".repeat(64),
            account: "-".into(),
            issued: now.unix_timestamp(),
            expires: now.unix_timestamp() + 100,
            signature: String::new(),
        };
        order = order.sign(&key).unwrap();
        assert!(order.verify_with(key.verifying_key(), &target, now).is_ok());
        assert!(order.verify(&target, now).is_err());
        assert!(
            order
                .verify_with(key.verifying_key(), &"B".repeat(64), now)
                .is_err()
        );
        assert!(
            order
                .verify_with(
                    key.verifying_key(),
                    &target,
                    now + time::Duration::seconds(100)
                )
                .is_err()
        );
        order.operation = "rollback".into();
        assert!(
            order
                .verify_with(key.verifying_key(), &target, now)
                .is_err()
        );
        order.operation = "install".into();
        assert!(order.canonical().is_err());
        order.account = "D".repeat(64);
        order.package_id = format!("app-{}", order.sha256.to_ascii_lowercase());
        assert!(order.canonical().is_ok());
        order.version = "a|b".into();
        assert!(order.canonical().is_err());
    }
}
