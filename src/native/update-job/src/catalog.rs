//! Bind catalog metadata to an independently verified software ticket.
mod entry;
use crate::{MaintenanceOrder, require};
pub use entry::Entry;
use std::io;

impl Entry {
    pub fn parse(bytes: &[u8], order: &MaintenanceOrder) -> io::Result<Self> {
        require((1..=8192).contains(&bytes.len()))?;
        let item: Self = serde_json::from_slice(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        require(
            order.is_software()
                && order.package_id == item.id
                && order.version == item.version
                && order.sha256 == item.sha256,
        )?;
        item.verify(&entry::authority()?)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        Ok(item)
    }
}
