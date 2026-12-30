//! Bind catalog metadata to an independently verified software ticket.
mod entry;
use crate::{MaintenanceOrder, VersionInfo, require};
pub use entry::Entry;
use std::{io, path::Path};

pub fn label(s: &str, max: usize) -> bool {
    entry::label(s, max)
}

/// Catalog version labels fall back to the numeric file version for PE images.
pub fn exe_identity(path: &Path) -> io::Result<(String, String)> {
    let info = VersionInfo::read(path)?;
    let name = info.string("ProductName")?.trim().to_owned();
    let mut version = info
        .string("ProductVersion")
        .unwrap_or_default()
        .trim()
        .to_owned();
    if !entry::label(&version, 48) {
        let fixed = info.query(r"\", true)?;
        require(fixed.len() >= 26 && fixed[..2] == [0x04bd, 0xfeef])?;
        version = format!("{}.{}.{}.{}", fixed[5], fixed[4], fixed[7], fixed[6]);
    }
    Ok((name, version))
}

impl Entry {
    /// Validate the review payload against the same fields the controller will sign.
    pub fn validate_candidate(&self) -> io::Result<()> {
        require(self.signature.is_empty())?;
        self.message().map(drop)
    }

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
