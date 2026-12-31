//! Windows Installer databases are opened read-only. The Appx reader extracts
//! only the signed manifest, without unpacking payloads or activating the app.
#[cfg(feature = "native-host")]
use rd_update_job::mailbox::SoftwareExit;
use std::{io, os::windows::ffi::OsStrExt, path::Path};
#[cfg(feature = "native-host")]
use windows::{
    Foundation::Uri,
    Management::Deployment::{DeploymentOptions, PackageManager},
    Win32::{Foundation::ERROR_PACKAGES_IN_USE, UI::Shell::UrlCreateFromPathW},
    core::{HRESULT, HSTRING, PWSTR},
};
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, RPC_E_CHANGED_MODE},
        Storage::Packaging::Appx::{APPX_FOOTPRINT_FILE_TYPE_MANIFEST, AppxFactory, IAppxFactory},
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, STGM_READ, STGM_SHARE_DENY_WRITE},
            WinRT::{RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
        },
        UI::Shell::SHCreateStreamOnFileW,
    },
    core::{PCWSTR, Result as WinResult},
};
use windows_sys::Win32::{
    Foundation::ERROR_NO_MORE_ITEMS, System::ApplicationInstallationAndServicing::*,
};

const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

struct Msi(MSIHANDLE);

impl Drop for Msi {
    fn drop(&mut self) {
        unsafe { MsiCloseHandle(self.0) };
    }
}

impl Msi {
    fn property(&self, name: &str) -> io::Result<String> {
        let sql: Vec<u16> = format!("SELECT `Value` FROM `Property` WHERE `Property`='{name}'")
            .encode_utf16()
            .chain([0])
            .collect();
        unsafe {
            let mut handle = 0;
            if MsiDatabaseOpenViewW(self.0, sql.as_ptr(), &mut handle) != 0 {
                return Err(INVALID.into());
            }
            let view = Msi(handle);
            if MsiViewExecute(view.0, 0) != 0 {
                return Err(INVALID.into());
            }
            match MsiViewFetch(view.0, &mut handle) {
                ERROR_NO_MORE_ITEMS => return Ok(String::new()),
                0 => (),
                _ => return Err(INVALID.into()),
            }
            let row = Msi(handle);
            let mut value = [0u16; 512];
            let mut len = value.len() as u32;
            if MsiRecordGetStringW(row.0, 1, value.as_mut_ptr(), &mut len) != 0 {
                return Err(INVALID.into());
            }
            String::from_utf16(&value[..len as usize]).map_err(|_| INVALID.into())
        }
    }
}

pub(super) fn msi(path: &Path) -> io::Result<(String, String)> {
    let mut handle = 0;
    if unsafe { MsiOpenDatabaseW(wide(path).as_ptr(), MSIDBOPEN_READONLY, &mut handle) } != 0 {
        return Err(INVALID.into());
    }
    let db = Msi(handle);
    if !matches!(db.property("ALLUSERS")?.as_str(), "" | "2") {
        return Err(INVALID.into());
    }
    Ok((db.property("ProductName")?, db.property("ProductVersion")?))
}

// Review can run on a UI apartment. Deployment runs on the worker thread.
struct Apartment;
impl Apartment {
    fn enter() -> WinResult<Self> {
        unsafe {
            match RoInitialize(RO_INIT_MULTITHREADED) {
                Err(e) if e.code() == RPC_E_CHANGED_MODE => RoInitialize(RO_INIT_SINGLETHREADED)?,
                result => result?,
            }
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

fn manifest(path: &Path) -> WinResult<Vec<u8>> {
    let _apartment = Apartment::enter()?;
    unsafe {
        let factory: IAppxFactory = CoCreateInstance(&AppxFactory, None, CLSCTX_INPROC_SERVER)?;
        let input = SHCreateStreamOnFileW(
            PCWSTR(wide(path).as_ptr()),
            (STGM_READ | STGM_SHARE_DENY_WRITE).0,
        )?;
        let package = factory.CreatePackageReader(&input)?;
        let file = package.GetFootprintFile(APPX_FOOTPRINT_FILE_TYPE_MANIFEST)?;
        let size = file.GetSize()?;
        if !(1..=1024 * 1024).contains(&size) {
            return Err(E_INVALIDARG.into());
        }
        let mut bytes = vec![0u8; size as usize];
        let mut read = 0;
        file.GetStream()?
            .Read(bytes.as_mut_ptr().cast(), size as u32, Some(&mut read))
            .ok()?;
        if read != size as u32 {
            return Err(E_INVALIDARG.into());
        }
        Ok(bytes)
    }
}

fn metadata(text: &str) -> io::Result<(String, String)> {
    let xml = roxmltree::Document::parse(text).map_err(|_| INVALID)?;
    let mut identities = xml
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("Identity"));
    let identity = identities.next().ok_or(INVALID)?;
    if identities.next().is_some()
        || xml.descendants().any(|n| {
            matches!(
                n.attribute("Name"),
                Some("allowElevation" | "packagedServices")
            )
        })
    {
        return Err(INVALID.into());
    }
    let title = xml
        .descendants()
        .find(|n| n.has_tag_name("DisplayName"))
        .and_then(|n| n.text())
        .filter(|s| !s.is_empty() && !s.to_ascii_lowercase().starts_with("ms-resource:"))
        .or_else(|| identity.attribute("Name"))
        .unwrap_or_default();
    Ok((
        title.to_owned(),
        identity.attribute("Version").unwrap_or_default().to_owned(),
    ))
}

pub(super) fn msix(path: &Path) -> io::Result<(String, String)> {
    let bytes = manifest(path).map_err(|_| INVALID)?;
    metadata(&super::xml_text(&bytes)?)
}

#[cfg(feature = "native-host")]
fn add_package(path: &Path) -> WinResult<()> {
    let _apartment = Apartment::enter()?;
    let mut url = vec![0u16; 32768];
    let mut len = url.len() as u32;
    unsafe {
        UrlCreateFromPathW(
            PCWSTR(wide(path).as_ptr()),
            PWSTR(url.as_mut_ptr()),
            &mut len,
            0,
        )?;
    }
    let uri = Uri::CreateUri(&HSTRING::from_wide(&url[..len as usize]))?;
    PackageManager::new()?
        .AddPackageAsync(&uri, None, DeploymentOptions::None)?
        .join()?
        .ExtendedErrorCode()?
        .ok()
}

#[cfg(feature = "native-host")]
pub(super) fn deploy(path: &Path) -> SoftwareExit {
    match add_package(path) {
        Ok(()) => SoftwareExit::Installed,
        Err(e) if e.code() == HRESULT::from_win32(ERROR_PACKAGES_IN_USE.0) => SoftwareExit::InUse,
        Err(_) => SoftwareExit::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn msix_uses_identity_for_localized_titles_and_rejects_privileged_capabilities() {
        let xml = r#"<Package xmlns="urn:package" xmlns:r="urn:restricted"><Identity Name="Example" Version="1.0.0.0"/><Properties><DisplayName>ms-resource:title</DisplayName></Properties><Capabilities><r:Capability Name="internetClient"/></Capabilities></Package>"#;
        assert_eq!(metadata(xml).unwrap(), ("Example".into(), "1.0.0.0".into()));
        for name in ["allowElevation", "packagedServices"] {
            assert!(metadata(&xml.replace("internetClient", name)).is_err());
        }
    }
}
