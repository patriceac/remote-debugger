//! Local verification, protected installation and recovery shared by the Windows packager,
//! signed host, support service and updater.
mod authenticode;
pub mod catalog;
pub mod durable;
#[cfg(test)]
mod fixture;
pub mod identity;
pub mod journal;
pub mod legacy;
mod manifest;
mod order;
pub mod security;
pub mod service;
pub mod storage;
pub mod user_package;
mod version_info;

use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use subtle::ConstantTimeEq;
use windows_sys::Win32::Storage::FileSystem::*;

pub use authenticode::Publisher;
pub use manifest::WindowsManifest;
pub use order::{AUTHORITY, MaintenanceOrder};
pub use version_info::version;
pub(crate) use version_info::{VersionInfo, checked, require, wide};

/// Authenticode certificate pin for the installed Windows client and support host.
pub const DEBUGGER_PUBLISHER: &str =
    "772169E21DEBE5D4E39D74BE04F168038C539552844CA06F86766A5FAEAD36EC";

/// Diagnostics report the Windows FileVersion label verbatim. It may include
/// build text or use fewer than four components.
pub fn file_version_text(path: &Path) -> io::Result<String> {
    VersionInfo::read(path)?.string("FileVersion")
}

pub fn file_version(path: &Path) -> io::Result<[u32; 4]> {
    version(&file_version_text(path)?)
}

/// Return true for a 32-byte digest encoded in the uppercase format used on the wire.
pub fn digest_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
}

fn same_hash(actual: &str, expected: &str) -> bool {
    digest_id(actual)
        && bool::from(
            actual
                .as_bytes()
                .ct_eq(expected.to_ascii_uppercase().as_bytes()),
        )
}

/// Metadata in update.snapshot and in a recorded Windows update. Parsing does
/// not authenticate a file. Only Product::verify can confirm installed bytes.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutableSnapshot {
    path: std::path::PathBuf,
    pub size: u64,
    pub sha256: String,
    pub file_version: Option<String>,
    pub signer_thumbprint: String,
}

impl ExecutableSnapshot {
    pub fn parse(value: &serde_json::Value) -> io::Result<Self> {
        let mut item: Self =
            serde::Deserialize::deserialize(value).map_err(|_| io::ErrorKind::InvalidData)?;
        item.sha256.make_ascii_uppercase();
        item.signer_thumbprint.make_ascii_uppercase();
        require(
            item.path.is_absolute()
                && (1..=1_073_741_824).contains(&item.size)
                && digest_id(&item.sha256)
                && digest_id(&item.signer_thumbprint),
        )?;
        Ok(item)
    }

    pub fn release(&self) -> io::Result<[u32; 4]> {
        version(self.file_version.as_deref().unwrap_or_default())
    }

    pub fn same_image(&self, other: &Self) -> bool {
        self.size == other.size
            && same_hash(&self.sha256, &other.sha256)
            && same_hash(&self.signer_thumbprint, &other.signer_thumbprint)
    }
}

/// Hold a regular image open against replacement and modification while checking it.
pub fn pin_file(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let m = file.metadata()?;
    require(m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)?;
    Ok(file)
}

/// Hash a complete stream, starting at its current position.
pub fn digest(mut input: impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut input, &mut hash)?;
    Ok(format!("{:X}", hash.finalize()))
}

/// Inspect signing integrity and return the validated leaf certificate SHA-256.
/// This does not establish trust in a new publisher. Use only for a previously
/// trusted executable or explicit provisioning. Use verify_pinned for updates.
pub fn inspect_signed(path: &Path) -> io::Result<String> {
    Ok(Publisher::inspect(path)?.fingerprint().to_owned())
}

/// Authenticate the embedded signature against the provisioned SHA-256 leaf pin.
/// Windows may flag an untrusted root only for an otherwise valid pinned signer.
pub fn verify_pinned(path: &Path, expected_sha256_pin: &str) -> io::Result<()> {
    if !same_hash(&inspect_signed(path)?, expected_sha256_pin) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

/// Exact resource fields for local packaging tools. Read under the same lock as
/// the signature check, requiring numeric and textual file versions to agree.
pub struct SignedImageIdentity {
    pub product: String,
    pub original: String,
    pub description: String,
    pub file_version: String,
    pub comments: Option<String>,
}

impl SignedImageIdentity {
    pub fn inspect(path: &Path, publisher: &str) -> io::Result<Self> {
        let _held = pin_file(path)?;
        verify_pinned(path, publisher)?;
        let info = VersionInfo::read(path)?;
        Ok(Self {
            product: info.string("ProductName")?,
            original: info.string("OriginalFilename")?,
            description: info.string("FileDescription")?,
            file_version: info.signed_file_version()?,
            comments: info.string("Comments").ok(),
        })
    }
}

/// Version resources read from a verified RD executable.
#[derive(Debug)]
pub struct Product {
    pub version: String,
    pub source_commit: Option<String>,
    pub standby: bool,
}

impl Product {
    /// Validate the RD publisher and product before returning the version.
    pub fn inspect(path: &Path, pin: &str) -> io::Result<Self> {
        let _held = pin_file(path)?;
        verify_pinned(path, pin)?;
        let info = VersionInfo::read(path)?;
        require(
            info.string("ProductName")? == "RemoteDebugger"
                && info.string("OriginalFilename")? == "RemoteDebugger.dll",
        )?;
        Ok(Self {
            version: info.signed_file_version()?,
            source_commit: info
                .string("ProductVersion")
                .ok()
                .and_then(|v| v.split('+').nth(1).map(str::to_owned)),
            standby: info
                .string("Comments")
                .is_ok_and(|c| c == "RemoteDebugger.Windows.standby-v1"),
        })
    }

    /// Check the full digest, authenticated product and release number under a single file lock.
    pub fn verify(path: &Path, number: &str, hash: &str, pin: &str) -> io::Result<Self> {
        let held = pin_file(path)?;
        require(same_hash(&digest(&held)?, hash))?;
        let info = Self::inspect(path, pin)?;
        require(version(&info.version)? == version(number)?)?;
        Ok(info)
    }
}

/// Verify exact bytes, pinned publisher, product name, original filename and version.
pub fn verify_package(
    path: &Path,
    expected_version: &str,
    expected_sha256: &str,
    expected_sha256_pin: &str,
) -> io::Result<()> {
    Product::verify(path, expected_version, expected_sha256, expected_sha256_pin).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_comparisons() {
        assert_eq!(version("1.2.3").unwrap(), version("1.2.3.0").unwrap());
        assert!(version("1.12.0").unwrap() > version("1.9.9").unwrap());
        for v in ["1.0", "0.b.0", "1.2.3.-1", "1.0.0.0.0", "0.1.2147483648"] {
            assert!(version(v).is_err())
        }
    }

    #[test]
    fn unsigned_binary_is_never_an_update() {
        assert!(inspect_signed(&std::env::current_exe().unwrap()).is_err());
    }

    #[test]
    #[ignore = "requires a local signed RD build"]
    fn verify_local_release() {
        let path = std::env::var_os("RD_TEST_SIGNED_IMAGE").unwrap();
        let path = Path::new(&path);
        let pin = inspect_signed(path).unwrap();
        let product = Product::inspect(path, &pin).unwrap();
        assert!(product.standby);
        let hash = digest(pin_file(path).unwrap()).unwrap();
        verify_package(path, &product.version, &hash, &pin).unwrap();
        assert!(verify_package(path, "0.0.0", &hash, &pin).is_err());
        assert!(verify_pinned(path, &"0".repeat(64)).is_err());
    }
}
