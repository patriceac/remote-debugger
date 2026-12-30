//! Authenticated Windows maintenance jobs. Only the controller supplies the
//! actor, job ID, validity window and administrator signature.
use super::{Controller, invalid, is_hex};
use bytes::Bytes;
use p256::ecdsa::SigningKey;
use rd_update_job::{MaintenanceOrder, digest_id};
use serde::Deserialize;
use std::io;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Submission {
    pub target: String,
    pub operation: String,
    pub package_id: String,
    pub version: String,
    pub sha256: String,
    pub account: String,
    pub device_account: String,
}

impl Submission {
    fn into_order(self, actor: &str) -> io::Result<MaintenanceOrder> {
        let package_id = if self.operation == "install" {
            if self.account != self.device_account || !digest_id(&self.account) {
                return Err(invalid("Select the Windows account for this installation."));
            }
            self.package_id
        } else {
            "remote-debugger".into()
        };
        let issued = OffsetDateTime::now_utc().unix_timestamp();
        Ok(MaintenanceOrder {
            id: Uuid::new_v4().simple().to_string(),
            actor: actor.to_owned(),
            target: self.target,
            operation: self.operation,
            package_id,
            version: self.version,
            sha256: self.sha256,
            account: self.account,
            issued,
            expires: issued + MaintenanceOrder::MAX_AGE,
            signature: String::new(),
        })
    }
}

impl Controller {
    pub(super) fn maintenance_request(
        &self,
        suffix: &str,
        body: Option<Vec<u8>>,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Bytes> {
        self.runtime
            .block_on(self.network.maintenance_request(suffix, body, cancelled))
    }

    pub fn maintenance_status(&self, cancelled: &dyn Fn() -> bool) -> io::Result<Bytes> {
        self.maintenance_request("/status", None, cancelled)
    }

    pub fn maintenance_release(
        &self,
        software: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Bytes> {
        let suffix = if software {
            "/software.json"
        } else {
            "/latest.json"
        };
        self.maintenance_request(suffix, None, cancelled)
    }

    pub fn maintenance_cancel(&self, id: &str, cancelled: &dyn Fn() -> bool) -> io::Result<()> {
        if !is_hex(id, 32) || id.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(invalid("Invalid job ID."));
        }
        let body = serde_json::to_vec(&serde_json::json!({"id":id}))?;
        self.maintenance_request("/cancel", Some(body), cancelled)?;
        Ok(())
    }

    pub fn maintenance_submit(
        &self,
        request: Submission,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<String> {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let order = request.into_order(self.network.profile.identity.fingerprint())?;
        let signed = order.sign(&SigningKey::from(self.network.checked_key()?))?;
        self.maintenance_request("", Some(serde_json::to_vec(&signed)?), cancelled)?;
        Ok(signed.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_binds_the_selected_account_and_controller_identity() {
        let actor = "B".repeat(64);
        let request = |device_account| Submission {
            target: "A".repeat(64),
            operation: "install".into(),
            package_id: "solitaire-collection".into(),
            version: "1.4.0".into(),
            sha256: "C".repeat(64),
            account: "D".repeat(64),
            device_account,
        };
        assert!(request("E".repeat(64)).into_order(&actor).is_err());
        let order = request("D".repeat(64)).into_order(&actor).unwrap();
        assert_eq!(order.actor, actor);
        assert_eq!(order.expires - order.issued, 7 * 86400);
        let signed = order
            .sign(&SigningKey::from_slice(&[11; 32]).unwrap())
            .unwrap();
        assert_eq!(signed.signature.len(), 88);
    }
}
