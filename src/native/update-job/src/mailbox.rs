//! Software mailbox records shared by the updater and the console broker.
use crate::{MaintenanceOrder, digest_id, durable};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{io, path::Path};
use time::{Duration, OffsetDateTime, serde::rfc3339};

#[derive(Serialize, Deserialize)]
pub struct Ticket {
    pub order: MaintenanceOrder,
    pub phase: String,
    #[serde(with = "rfc3339")]
    pub until: OffsetDateTime,
}

pub const LEASE: Duration = Duration::seconds(90);

pub fn read<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match durable::read(path, 8192) {
        Ok(bytes) => durable::decode(&bytes).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Wire values shared with SoftwareMailbox and ResultCode::label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum SoftwareExit {
    Prepared = 20,
    PendingActivation = 21,
    Installed = 22,
    Retry = 23,
    NoUser = 24,
    Elevated = 25,
    InvalidPackage = 26,
    Failed = 27,
    Superseded = 28,
    LauncherPending = 29,
    StorageFailure = 30,
    Reverted = 31,
    InUse = 32,
    Interrupted = 33,
}

#[derive(Serialize, Deserialize)]
pub struct ResultCode {
    pub id: String,
    pub phase: String,
    pub exit: i32,
    #[serde(with = "rfc3339")]
    pub at: OffsetDateTime,
    #[serde(with = "rfc3339")]
    pub until: OffsetDateTime,
}

impl ResultCode {
    pub fn answers(&self, request: &Ticket) -> bool {
        self.id == request.order.id
            && self.phase == request.phase
            && (self.until == request.until || self.at >= request.until - LEASE)
    }
    pub fn label(&self) -> String {
        const EXITS: [&str; 14] = [
            "Prepared",
            "PendingActivation",
            "Installed",
            "Retry",
            "NoUser",
            "Elevated",
            "InvalidPackage",
            "Failed",
            "Superseded",
            "LauncherPending",
            "StorageFailure",
            "Reverted",
            "InUse",
            "Interrupted",
        ];
        self.exit
            .checked_sub(20)
            .and_then(|i| EXITS.get(i as usize))
            .map_or_else(|| self.exit.to_string(), |v| v.to_string())
    }
}

impl Ticket {
    /// Check local session scope separately from MaintenanceOrder::verify.
    pub fn matches_session(&self, target: &str, sid: &str, now: OffsetDateTime) -> bool {
        self.order.is_software()
            && self.order.target == target
            && digest_id(target)
            && !sid.trim().is_empty()
            && matches!(self.phase.as_str(), "prepare" | "install" | "inspect")
            && self.until > now
            && self.until - now <= Duration::minutes(2)
            && self.order.account
                == format!(
                    "{:X}",
                    Sha256::digest(format!("RemoteDebugger.WindowsUser.v1|{target}|{sid}"))
                )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_matches_only_the_bound_account_and_current_delivery_window() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let target = "D".repeat(64);
        let sid = "S-1-5-21-99";
        let mut ticket = Ticket {
            order: MaintenanceOrder {
                id: "a".repeat(32),
                actor: "C".repeat(64),
                target: target.clone(),
                operation: "install".into(),
                package_id: "solitaire-collection".into(),
                version: "0.1.1".into(),
                sha256: "B".repeat(64),
                // MaintenanceOrder.UserId(target, sid), computed by .NET.
                account: "02E96878EDE7044070BE9CCCB93AAA2F8E268AC46C96DFB7403105B6F1BD5892".into(),
                issued: 1,
                expires: 300,
                signature: String::new(),
            },
            phase: "prepare".into(),
            until: now + LEASE,
        };
        assert!(ticket.matches_session(&target, sid, now));
        assert!(!ticket.matches_session(&target, "S-1-5-21-98", now));
        assert!(!ticket.matches_session(&target, sid, ticket.until));
        ticket.until = now + Duration::seconds(120);
        assert!(ticket.matches_session(&target, sid, now));
        ticket.until += Duration::nanoseconds(1);
        assert!(!ticket.matches_session(&target, sid, now));
    }
}
