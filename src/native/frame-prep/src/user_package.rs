//! Interactive worker side of the signed Solitaire package contract.
use rd_update_job::{durable, mailbox::SoftwareExit, user_package::UserPackage};
use std::{io, path::Path, process::Command, ptr, slice};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        System::Registry::*,
    },
    core::PCWSTR,
    w,
};

const UNINSTALL: PCWSTR = w!(
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{A8CD70C5-78A3-48B6-A13D-F249CB48D7E1}_is1"
);
const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;

struct Registration(HKEY);
impl Drop for Registration {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

impl Registration {
    fn open() -> io::Result<Option<Self>> {
        let mut key = ptr::null_mut();
        match unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, UNINSTALL, 0, KEY_QUERY_VALUE, &mut key) } {
            0 => Ok(Some(Self(key))),
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn value(&self, name: PCWSTR) -> io::Result<String> {
        let mut data = vec![0u16; 32768];
        let mut bytes = size_of_val(data.as_slice()) as u32;
        let code = unsafe {
            RegGetValueW(
                self.0,
                ptr::null(),
                name,
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if code != 0 || !bytes.is_multiple_of(2) {
            return Err(INVALID.into());
        }
        data.truncate(bytes as usize / 2);
        if data.pop() != Some(0) || data.contains(&0) {
            return Err(INVALID.into());
        }
        String::from_utf16(&data).map_err(|_| INVALID.into())
    }

    fn version(&self, root: &str) -> io::Result<String> {
        let location = self.value(w!("InstallLocation"))?;
        let location = location.strip_suffix(['\\', '/']).unwrap_or(&location);
        let a: Vec<_> = location.encode_utf16().collect();
        let b: Vec<_> = root.encode_utf16().collect();
        if unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
        } != CSTR_EQUAL
        {
            return Err(INVALID.into());
        }
        self.value(w!("DisplayVersion"))
    }
}

fn language(saved: Option<&str>, locale: &str) -> &'static str {
    match saved {
        Some("english") => "english",
        Some("french") => "french",
        Some("spanish") => "spanish",
        _ => match locale {
            "fr" => "french",
            "es" => "spanish",
            _ => "english",
        },
    }
}

pub(super) fn setup_language(locale: &str) -> io::Result<&'static str> {
    let saved = Registration::open()?.and_then(|key| key.value(w!("Inno Setup: Language")).ok());
    Ok(language(saved.as_deref(), locale))
}

pub(super) fn installed(
    package: &UserPackage,
    root: &Path,
    inspect: bool,
) -> io::Result<Option<SoftwareExit>> {
    durable::safe(root)?;
    let name = root.to_str().ok_or(INVALID)?;
    let registered = Registration::open()?
        .map(|key| key.version(name))
        .transpose()?;
    package.check_selection(root, registered.as_deref(), inspect)
}

pub(super) fn resume(package: &UserPackage, root: &Path) -> io::Result<()> {
    let dir = root.join("versions").join(&package.version);
    let helper = dir.join("Activate.exe");
    let _held = package.verify_helper(&helper)?;
    // The helper serializes retries and rechecks the pending selection.
    drop(
        Command::new(helper)
            .arg("--finish")
            .current_dir(dir)
            .spawn()?,
    );
    Ok(())
}

/// Only the maintenance UI still needs a managed view of the signed release.
/// # Safety
/// The manifest and output buffers must be valid, disjoint and live for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_user_package(
    manifest: *const u8,
    len: usize,
    output: *mut u8,
    capacity: usize,
) -> i32 {
    if manifest.is_null() || !(1..=16384).contains(&len) || output.is_null() || capacity > 512 {
        return -1;
    }
    let bytes = unsafe { slice::from_raw_parts(manifest, len) };
    let Ok(package) = UserPackage::parse(bytes, None) else {
        return -1;
    };
    let details = serde_json::json!({
        "product": package.product, "version": package.version, "sha256": package.sha256
    })
    .to_string();
    if details.len() > capacity {
        return -1;
    }
    unsafe { ptr::copy_nonoverlapping(details.as_ptr(), output, details.len()) };
    details.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_supported_install_languages_override_the_ui_locale() {
        assert_eq!(language(Some("spanish"), "fr"), "spanish");
        assert_eq!(language(Some("other"), "fr"), "french");
        assert_eq!(language(None, "de"), "english");
    }
}
