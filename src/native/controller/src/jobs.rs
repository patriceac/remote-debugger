//! Authenticated Windows maintenance jobs. Only the controller supplies the
//! actor, job ID, validity window and administrator signature.
use super::{Controller, invalid, is_hex};
use bytes::Bytes;
use p256::ecdsa::SigningKey;
use rd_update_job::MaintenanceOrder;
use std::io;
use time::OffsetDateTime;
use uuid::Uuid;

pub struct Submission {
    pub target: String,
    pub rollback: bool,
    pub version: String,
    pub sha256: String,
}

impl Submission {
    fn into_order(self, actor: &str) -> MaintenanceOrder {
        let issued = OffsetDateTime::now_utc().unix_timestamp();
        MaintenanceOrder {
            id: Uuid::new_v4().simple().to_string(),
            actor: actor.to_owned(),
            target: self.target,
            operation: if self.rollback { "rollback" } else { "repair" }.into(),
            package_id: MaintenanceOrder::PRODUCT.into(),
            version: self.version,
            sha256: self.sha256,
            account: "-".into(),
            issued,
            expires: issued + MaintenanceOrder::MAX_AGE,
            signature: String::new(),
        }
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

    pub fn maintenance_release(&self, cancelled: &dyn Fn() -> bool) -> io::Result<Bytes> {
        self.maintenance_request("/latest.json", None, cancelled)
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
        let order = request.into_order(self.network.profile.fingerprint());
        let signed = order.sign(&SigningKey::from(self.network.checked_key()?))?;
        self.maintenance_request("", Some(serde_json::to_vec(&signed)?), cancelled)?;
        Ok(signed.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_debugger_repair_and_rollback_can_be_submitted() {
        let actor = "B".repeat(64);
        let request = |rollback| Submission {
            target: "A".repeat(64),
            rollback,
            version: "1.4.0".into(),
            sha256: "C".repeat(64),
        };
        let order = request(false).into_order(&actor);
        assert_eq!(order.operation, "repair");
        assert_eq!(request(true).into_order(&actor).operation, "rollback");
        assert_eq!(order.package_id, MaintenanceOrder::PRODUCT);
        assert_eq!(order.account, "-");
        assert_eq!(order.actor, actor);
        assert_eq!(order.expires - order.issued, 7 * 86400);
        let signed = order
            .sign(&SigningKey::from_slice(&[11; 32]).unwrap())
            .unwrap();
        assert_eq!(signed.signature.len(), 88);
    }
}
