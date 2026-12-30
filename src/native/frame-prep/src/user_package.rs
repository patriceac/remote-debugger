//! Interactive worker side of the signed Solitaire package contract.
use rd_update_job::{MaintenanceOrder, durable, user_package::UserPackage};
use std::{io, path::Path, process::Command, ptr, slice, str};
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

// Wire values shared with NativeUserPackage.cs.
const PARSE: i32 = 0;
const VERIFY_INSTALLER: i32 = 1;
const INSTALLED: i32 = 2;
const INSPECT: i32 = 3;
const RESUME_ACTIVATION: i32 = 4;
const LANGUAGE: i32 = 5;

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

fn write(output: &mut [u8], data: &[u8]) -> io::Result<i32> {
    output
        .get_mut(..data.len())
        .ok_or(INVALID)?
        .copy_from_slice(data);
    Ok(data.len() as i32)
}

fn run(action: i32, bytes: &[u8], context: &[u8], output: &mut [u8]) -> io::Result<i32> {
    if action == LANGUAGE {
        let saved =
            Registration::open()?.and_then(|key| key.value(w!("Inno Setup: Language")).ok());
        let locale = str::from_utf8(context).map_err(|_| INVALID)?;
        return write(output, language(saved.as_deref(), locale).as_bytes());
    }
    let order: Option<MaintenanceOrder> = if action == PARSE && !context.is_empty() {
        Some(durable::decode(context)?)
    } else {
        None
    };
    let package = UserPackage::parse(bytes, order.as_ref())?;
    if action == PARSE {
        // Only the validated fields cross back to the host. Never deserialize
        // the untrusted original twice with different JSON naming rules.
        let details = serde_json::json!({
            "product": package.product, "version": package.version,
            "sha256": package.sha256, "size": package.size
        });
        return write(output, details.to_string().as_bytes());
    }
    let name = str::from_utf8(context).map_err(|_| INVALID)?;
    let path = Path::new(name);
    durable::safe(path)?;
    match action {
        VERIFY_INSTALLER => package.verify_installer(path)?,
        INSTALLED | INSPECT => {
            let registered = Registration::open()?
                .map(|key| key.version(name))
                .transpose()?;
            return Ok(package
                .check_selection(path, registered.as_deref(), action == INSPECT)?
                .map_or(0, |exit| exit as i32));
        }
        RESUME_ACTIVATION => {
            let dir = path.join("versions").join(&package.version);
            let helper = dir.join("Activate.exe");
            let _held = package.verify_helper(&helper)?;
            // The helper serializes retries and rechecks the pending selection.
            drop(
                Command::new(helper)
                    .arg("--finish")
                    .current_dir(dir)
                    .spawn()?,
            );
        }
        _ => return Err(INVALID.into()),
    }
    Ok(0)
}

/// # Safety
/// Nonempty input buffers must be readable for the supplied lengths. Output
/// must be writable and disjoint. No buffer is retained after this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_user_package(
    action: i32,
    manifest: *const u8,
    len: usize,
    context: *const u8,
    count: usize,
    output: *mut u8,
    capacity: usize,
) -> i32 {
    if !(PARSE..=LANGUAGE).contains(&action)
        || len > 16384
        || count > 131072
        || capacity > 512
        || (len > 0 && manifest.is_null())
        || (count > 0 && context.is_null())
        || (capacity > 0 && output.is_null())
    {
        return -1;
    }
    let bytes = if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(manifest, len) }
    };
    let arg = if count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(context, count) }
    };
    let dst = if capacity == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(output, capacity) }
    };
    match run(action, bytes, arg, dst) {
        Ok(result) => result,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::StorageFull
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::WouldBlock
            ) || matches!(e.raw_os_error(), Some(32 | 33)) =>
        {
            -2
        }
        Err(_) => -1,
    }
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
