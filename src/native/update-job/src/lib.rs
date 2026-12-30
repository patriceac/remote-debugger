//! Verification shared by the Windows application packager and the fixed updater job.
//! The library never contacts the network, mutates the installation or starts a process.
mod authenticode;
mod order;

use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    ptr::null_mut,
    slice,
};
use subtle::ConstantTimeEq;
use windows_sys::Win32::Storage::FileSystem::*;

pub use authenticode::Publisher;
pub use order::MaintenanceOrder;

pub(crate) fn require(valid: bool) -> io::Result<()> {
    valid
        .then_some(())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

pub(crate) fn checked(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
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

/// Compare three- or four-part release numbers numerically. A missing revision is zero.
pub fn version(value: &str) -> io::Result<[u32; 4]> {
    let mut fields = [0; 4];
    let mut parts = value.split('.');
    for (i, field) in fields.iter_mut().enumerate() {
        let Some(s) = parts.next() else {
            require(i == 3)?;
            break;
        };
        require(!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))?;
        *field = s.parse::<i32>().map_err(|_| io::ErrorKind::InvalidData)? as u32;
    }
    require(parts.next().is_none())?;
    Ok(fields)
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
        let file_version = info.string("FileVersion")?;
        // VS_FIXEDFILEINFO consists of little-endian DWORDs. The version is
        // packed as major:minor and build:revision in the third and fourth.
        let fixed = info.query(r"\", true)?;
        require(fixed.len() >= 26 && fixed[..2] == [0x04bd, 0xfeef])?;
        require(
            version(&file_version)? == [fixed[5], fixed[4], fixed[7], fixed[6]].map(u32::from),
        )?;
        Ok(Self {
            product: info.string("ProductName")?,
            original: info.string("OriginalFilename")?,
            description: info.string("FileDescription")?,
            file_version,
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
        let file_version = info.string("FileVersion")?;
        version(&file_version)?;
        Ok(Self {
            version: file_version,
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

struct VersionInfo {
    data: Vec<u32>,
    language: u16,
    code_page: u16,
}

impl VersionInfo {
    fn read(path: &Path) -> io::Result<Self> {
        let name = wide(path);
        // File version data is an opaque aligned Windows buffer. VerQueryValueW
        // returns views into it that never escape the lifetime of the buffer.
        unsafe {
            let size = GetFileVersionInfoSizeW(name.as_ptr(), null_mut());
            require((1..=4 * 1024 * 1024).contains(&size))?;
            let mut data = vec![0u32; (size as usize).div_ceil(4)];
            checked(GetFileVersionInfoW(
                name.as_ptr(),
                0,
                size,
                data.as_mut_ptr().cast(),
            ))?;
            let mut info = Self {
                data,
                language: 0,
                code_page: 0,
            };
            let lang = info.query(r"\VarFileInfo\Translation", true)?;
            require(lang.len() >= 2)?;
            (info.language, info.code_page) = (lang[0], lang[1]);
            Ok(info)
        }
    }

    fn query(&self, key: &str, binary: bool) -> io::Result<&[u16]> {
        let mut ptr = null_mut();
        let mut n = 0;
        unsafe {
            checked(VerQueryValueW(
                self.data.as_ptr().cast(),
                wide(key).as_ptr(),
                &mut ptr,
                &mut n,
            ))?;
            let count = if binary { n / 2 } else { n } as usize;
            let start = ptr as usize;
            let range = self.data.as_ptr_range();
            require(
                !ptr.is_null()
                    && start.is_multiple_of(2)
                    && start >= range.start as usize
                    && start.saturating_add(count * 2) <= range.end as usize,
            )?;
            Ok(slice::from_raw_parts(ptr.cast(), count))
        }
    }

    fn string(&self, label: &str) -> io::Result<String> {
        let key = format!(
            r"\StringFileInfo\{:04x}{:04x}\{label}",
            self.language, self.code_page
        );
        let s = self.query(&key, false)?;
        String::from_utf16(s.strip_suffix(&[0]).unwrap_or(s))
            .map_err(|_| io::ErrorKind::InvalidData.into())
    }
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
