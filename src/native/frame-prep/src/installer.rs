//! Catalog review and installation use the same per-user profile checks.
#[cfg(feature = "native-host")]
mod command;
mod inno;
mod ms;

use rd_update_job::{Publisher, catalog, digest, pin_file};
#[cfg(feature = "native-host")]
use rd_update_job::{
    catalog::Entry,
    mailbox::SoftwareExit::{self, *},
};
use std::{
    fs::File,
    io::{self, Read},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr, slice,
};
use windows_sys::Win32::{Foundation::FreeLibrary, System::LibraryLoader::*};

const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;
pub(super) use rd_update_job::DEBUGGER_PUBLISHER as DEBUGGER;

struct Profile {
    kind: &'static str,
    name: String,
    version: String,
    publisher: String,
    pin: String,
}

fn xml_text(bytes: &[u8]) -> io::Result<String> {
    let utf16 = match bytes {
        [0xff, 0xfe, ..] => u16::from_le_bytes,
        [0xfe, 0xff, ..] => u16::from_be_bytes,
        _ => {
            return str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
                .map(str::to_owned)
                .map_err(|_| INVALID.into());
        }
    };
    if !bytes.len().is_multiple_of(2) {
        return Err(INVALID.into());
    }
    char::decode_utf16(bytes[2..].as_chunks::<2>().0.iter().copied().map(utf16))
        .collect::<Result<_, _>>()
        .map_err(|_| INVALID.into())
}

fn as_invoker(bytes: &[u8]) -> io::Result<()> {
    let text = xml_text(bytes)?;
    let doc = roxmltree::Document::parse(&text).map_err(|_| INVALID)?;
    let mut levels = doc
        .descendants()
        .filter(|n| n.has_tag_name("requestedExecutionLevel"));
    let level = levels.next().ok_or(INVALID)?;
    if levels.next().is_some()
        || level.attribute("level") != Some("asInvoker")
        || !matches!(level.attribute("uiAccess"), None | Some("false"))
    {
        return Err(INVALID.into());
    }
    Ok(())
}

fn user_manifest(path: &Path) -> io::Result<()> {
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // Read RT_MANIFEST #1 as data. Never load executable code for review.
    unsafe {
        let module = LoadLibraryExW(
            name.as_ptr(),
            ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        );
        if module.is_null() {
            return Err(INVALID.into());
        }
        let result = (|| {
            let resource = FindResourceW(
                module,
                ptr::without_provenance(1),
                ptr::without_provenance(24),
            );
            if resource.is_null() {
                return Err(INVALID.into());
            }
            let size = SizeofResource(module, resource) as usize;
            if !(1..=262144).contains(&size) {
                return Err(INVALID.into());
            }
            let data = LoadResource(module, resource);
            if data.is_null() {
                return Err(INVALID.into());
            }
            let bytes = LockResource(data);
            if bytes.is_null() {
                return Err(INVALID.into());
            }
            as_invoker(slice::from_raw_parts(bytes.cast(), size))
        })();
        FreeLibrary(module);
        result
    }
}

fn exe_kind(path: &Path, file: &mut File, winget: bool) -> io::Result<&'static str> {
    user_manifest(path)?;
    let mut header = vec![0; file.metadata()?.len().min(8 * 1024 * 1024) as usize];
    file.read_exact(&mut header)?;
    let contains = |sig: &[u8]| header.windows(sig.len()).any(|w| w == sig);
    if contains(b"Inno Setup Setup Data") && inno::current_user(file).unwrap_or(winget) {
        return Ok("inno");
    }
    if winget && contains(b"NullsoftInst") {
        return Ok("nsis");
    }
    Err(INVALID.into())
}

fn read(path: &Path, winget: bool) -> io::Result<Profile> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .ok_or(INVALID)?
        .to_ascii_lowercase();
    let mut file = pin_file(path)?;
    if !(1..=512 * 1024 * 1024).contains(&file.metadata()?.len())
        || !matches!(ext.as_str(), "exe" | "msi" | "msix")
    {
        return Err(INVALID.into());
    }
    let (publisher, pin) =
        Publisher::catalog_signer(path).map_err(|_| io::ErrorKind::PermissionDenied)?;
    if pin == DEBUGGER {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let (kind, (name, version)) = match ext.as_str() {
        "msi" => ("msi", ms::msi(path)?),
        "msix" => ("msix", ms::msix(path)?),
        _ => (
            exe_kind(path, &mut file, winget)?,
            catalog::exe_identity(path)?,
        ),
    };
    Ok(Profile {
        kind,
        name,
        version,
        publisher,
        pin,
    })
}

// The caller keeps this handle open against writes and replacement through setup.
#[cfg(feature = "native-host")]
pub(super) fn verify(file: &File, path: &Path, entry: &Entry) -> io::Result<()> {
    if file.metadata()?.len() != u64::from(entry.size) || digest(file)? != entry.sha256 {
        return Err(INVALID.into());
    }
    let actual = read(path, entry.source == "winget")?;
    if actual.kind != entry.kind
        || actual.pin != entry.publisher_sha256
        || actual.name != entry.name
        || (entry.source == "file" && actual.version != entry.version)
    {
        return Err(INVALID.into());
    }
    Ok(())
}

#[cfg(feature = "native-host")]
pub(super) fn install(
    entry: &Entry,
    file: &Path,
    eligible: impl FnOnce() -> Result<(), SoftwareExit>,
) -> Result<SoftwareExit, SoftwareExit> {
    if entry.kind == "msix" {
        eligible()?;
        return Ok(ms::deploy(file));
    }
    if command::in_use(&entry.name).map_err(|_| Failed)? {
        return Ok(InUse);
    }
    let mut setup = command::setup(&entry.kind, file).map_err(|_| InvalidPackage)?;
    eligible()?;
    Ok(match setup.status().map_err(|_| Failed)?.code() {
        Some(0) => Installed,
        Some(1618) => InUse,
        _ => Failed,
    })
}

/// Hold the same regular file against writes and replacement throughout review.
/// A WinGet source supplies the exact package ID, version and advertised digest.
pub(super) fn candidate(
    path: &Path,
    source: Option<(&str, &str, &str)>,
) -> io::Result<rd_controller::catalog::Entry> {
    let invalid_file = || io::Error::new(INVALID, "Select a regular installer of up to 512 MiB.");
    if !path.is_absolute() {
        return Err(invalid_file());
    }
    let held = pin_file(path).map_err(|_| invalid_file())?;
    let size = held.metadata().map_err(|_| invalid_file())?.len();
    if !(1..=512 * 1024 * 1024).contains(&size) {
        return Err(invalid_file());
    }
    let sha256 = digest(&held).map_err(|_| invalid_file())?;
    if source.is_some_and(|(_, _, expected)| expected != sha256) {
        return Err(io::Error::new(INVALID, "WinGet installer hash mismatch."));
    }
    let profile = read(path, source.is_some()).map_err(|e| {
        let message = match e.kind() {
            io::ErrorKind::PermissionDenied => "Windows could not verify the installer publisher.",
            io::ErrorKind::Unsupported => "Use the Remote Debugger tab for this publisher.",
            _ => "No verified silent per-user mode. Try the user version in WinGet.",
        };
        io::Error::new(e.kind(), message)
    })?;
    let (source, winget_id, version) = match source {
        Some((id, version, _)) => ("winget", id, version.to_owned()),
        None => ("file", "", profile.version),
    };
    let entry = rd_controller::catalog::Entry {
        id: format!("app-{}", sha256.to_ascii_lowercase()),
        name: profile.name,
        version,
        kind: profile.kind.into(),
        source: source.into(),
        winget_id: winget_id.into(),
        publisher: profile.publisher,
        publisher_sha256: profile.pin,
        sha256,
        size: size as u32,
        signature: String::new(),
    };
    entry.validate_candidate()?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a locally staged signed per-user Inno installer"]
    fn review_local_and_winget_candidates() {
        let path = std::path::PathBuf::from(std::env::var_os("RD_TEST_INNO_USER").unwrap());
        let local = candidate(&path, None).unwrap();
        assert_eq!(local.source, "file");
        assert_eq!(local.kind, "inno");
        assert!(local.winget_id.is_empty() && local.signature.is_empty());
        let selected = candidate(&path, Some(("Example.App", "1.2-beta", &local.sha256))).unwrap();
        assert_eq!(selected.id, local.id);
        assert_eq!(selected.publisher_sha256, local.publisher_sha256);
        assert_eq!(selected.version, "1.2-beta");
        assert_eq!(selected.winget_id, "Example.App");
        assert!(candidate(&path, Some(("Example.App", "1.2-beta", &"0".repeat(64)))).is_err());
    }

    #[test]
    fn manifest_requires_one_non_privileged_execution_level() {
        let level = r#"<requestedExecutionLevel level="asInvoker" uiAccess="false"/>"#;
        let xml = format!(r#"<assembly xmlns="urn:example">{level}</assembly>"#);
        assert!(as_invoker(xml.as_bytes()).is_ok());
        for invalid in [
            xml.replace("asInvoker", "requireAdministrator"),
            xml.replace("false", "true"),
            xml.replace(level, &level.repeat(2)),
            format!("<!DOCTYPE assembly>{xml}"),
        ] {
            assert!(as_invoker(invalid.as_bytes()).is_err());
        }
    }
}
