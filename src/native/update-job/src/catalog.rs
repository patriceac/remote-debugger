//! Read-only installer metadata for local catalog review.
use crate::{VersionInfo, require};
use std::{io, path::Path};

pub fn label(s: &str, max: usize) -> bool {
    s.len() <= max
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'+' | b'-'))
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
    if !label(&version, 48) {
        let fixed = info.query(r"\", true)?;
        require(fixed.len() >= 26 && fixed[..2] == [0x04bd, 0xfeef])?;
        version = format!("{}.{}.{}.{}", fixed[5], fixed[4], fixed[7], fixed[6]);
    }
    Ok((name, version))
}
