//! Windows Update all presentation and state transitions. The only network
//! call here is Controller::update_reports, a signed read-only roster query.
//! A private trial cannot start a batch, synchronize files, or schedule a push.
mod fleet;
mod local;
mod progress;
mod reports;

use rd_controller::Peer;
use rd_update_job::{Product, digest, digest_id, pin_file, version};
use std::{io, path::Path};

pub use fleet::{Acknowledgment, Blocked, Check, Fleet, LOCAL_TRIAL, POLL_INTERVAL};
pub use local::{Image, LocalStatus, Outcome, Receipt, Schedule, UpdateError, local_status};
pub use progress::{Progress, Timings, Tracker, active_stage, format_eta};
pub use reports::observation::{Activity, DeviceUpdate, observe_updates};
pub use reports::{confirm_hidden_services, updater_status};

/// The immutable *controller* image used for comparison, never a payload.
#[derive(Clone, Debug)]
pub struct Release {
    number: [u32; 4],
    hash: String,
    size: u64,
}

impl Release {
    /// Use a previously verified snapshot. The hash must identify the same
    /// executable as the controller's authenticated version probes.
    pub fn new(number: &str, hash: &str, size: u64) -> io::Result<Self> {
        if !(1..=1 << 30).contains(&size) || !digest_id(hash) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            number: version(number)?,
            hash: hash.into(),
            size,
        })
    }

    /// Snapshot a pinned signed application while holding its file against swaps.
    pub fn from_application(path: &Path, publisher_pin: &str) -> io::Result<Self> {
        let held = pin_file(path)?;
        let info = Product::inspect(path, publisher_pin)?;
        Self::new(&info.version, &digest(&held)?, held.metadata()?.len())
    }
}

/// Resource keys in the shared Windows RESX tables, including the detail tooltip.
pub fn state_key(state: &str) -> &'static str {
    match state {
        "phone" => "Available",
        "current" => "ClientUpToDate",
        "newer" | "conflict" => "UpdateControllerFirst",
        "available" => "UpdateAvailable",
        "offline" => "DeviceOffline",
        "scheduled" => "UpdateScheduled",
        "pending" => "ConnectionConfirmationPending",
        "published" => "LatestPublished",
        "legacy" => "InitialUpdateRequired",
        "busy" => "DeviceInUse",
        "failed" => "UpdateIncomplete",
        "queued" => "UpdateQueued",
        "preparing" => "PreparingUpdate",
        "hashing" => "PreparingUpdatePackage",
        "finalizing" => "FinalizingUpdate",
        "transferring" => "UpdatingDevice",
        "verifying" => "TransferVerifying",
        "restarting" => "TransferRestarting",
        "checking" => "CheckingVersion",
        _ => "AdminPcRequired",
    }
}

pub fn stage_key(stage: &str) -> &'static str {
    match stage {
        "checking" => "CheckingVersion",
        "transferring" => "ConnectionTransferring",
        "verifying" => "ConnectionVerifying",
        "restarting" => "ConnectionRestarting",
        "finalizing" => "Reconnecting",
        "complete" => "VersionSynchronized",
        _ => "PreparingUpdate",
    }
}

/// The list uses a shorter label than the tooltip for healthy online devices.
/// A live support session's own connected/reconnecting label takes precedence.
pub fn list_key(peer: &Peer, synchronizing: bool) -> &'static str {
    if synchronizing {
        stage_key(&peer.state)
    } else if !peer.online {
        "ConnectionOffline"
    } else if matches!(peer.state.as_str(), "phone" | "current" | "available") {
        "ConnectionOnline"
    } else {
        state_key(&peer.state)
    }
}
