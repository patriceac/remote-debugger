//! Crash recovery for the signed broker. No request chooses a filename. Keep
//! the pre-issue snapshot until all temporary settings have been restored.
use rd_update_job::durable;
use serde::Deserialize;
use std::{
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::ERROR_INVALID_DATA,
    UI::Shell::{CSIDL_COMMON_APPDATA, SHGetFolderPathW},
};

const LIMIT: usize = 1024 * 1024;
const FILE: &str = "power-operation.json";
pub(crate) const NAMES: [&str; 4] = [
    "AutoAdminLogon",
    "AutoLogonCount",
    "DefaultUserName",
    "DefaultDomainName",
];

fn path() -> io::Result<PathBuf> {
    let mut buffer = [0; 260];
    let hr = unsafe {
        SHGetFolderPathW(
            null_mut(),
            CSIDL_COMMON_APPDATA as i32,
            null_mut(),
            0,
            buffer.as_mut_ptr(),
        )
    };
    if hr != 0 {
        return Err(io::Error::from_raw_os_error(hr));
    }
    let len = buffer
        .iter()
        .position(|&n| n == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(PathBuf::from(OsString::from_wide(&buffer[..len]))
        .join(r"RemoteDebugger\Support")
        .join(FILE))
}

// Keep the service running if the primary disappeared during recovery, or if
// the broker cannot yet prove that both files have been removed.
pub(super) fn pending() -> bool {
    let Ok(primary) = path() else {
        return true;
    };
    primary.try_exists().unwrap_or(true)
        || durable::suffix(&primary, ".recovery")
            .try_exists()
            .unwrap_or(true)
}

// Preserve the original JSON bytes, including .NET timestamps and any nested
// restart authorization. Only the four saved Winlogon names can be restored.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    id: &'a str,
    action: &'a str,
    service_start: i32,
    #[serde(default)]
    issued: bool,
    #[serde(default)]
    one_time_login: bool,
    #[serde(borrow)]
    values: Vec<Setting<'a>>,
}

#[derive(Deserialize)]
struct Setting<'a> {
    name: &'a str,
    kind: i32,
    text: Option<String>,
    number: Option<i32>,
}

fn validate(bytes: &[u8]) -> io::Result<bool> {
    let record: Record = serde_json::from_slice(bytes)?;
    if record.id.len() != 32
        || !record.id.bytes().all(|n| n.is_ascii_hexdigit())
        || !matches!(record.action, "restart" | "shutdown")
        || !(2..=4).contains(&record.service_start)
        || record.values.len() > NAMES.len()
        || record.one_time_login
            && (record.action != "restart" || record.values.len() != NAMES.len())
        || NAMES
            .iter()
            .any(|name| record.values.iter().filter(|v| v.name == *name).count() > 1)
        || record.values.iter().any(|value| {
            !NAMES.contains(&value.name)
                || !matches!(
                    (value.kind, &value.text, value.number),
                    (-1, None, None) | (1, Some(_), None) | (4, None, Some(_))
                )
                || value.text.as_ref().is_some_and(|s| s.contains('\0'))
        })
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(record.issued)
}

fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let issued = validate(bytes)?;
    durable::save(path, bytes)?;
    if !issued {
        durable::save(&durable::suffix(path, ".recovery"), bytes)?;
    }
    Ok(())
}

fn load(path: &Path, mut accept: impl FnMut(&[u8]) -> bool) -> io::Result<bool> {
    let backup = durable::suffix(path, ".recovery");
    let mut invalid = false;
    for candidate in [path, &backup] {
        match durable::read(candidate, LIMIT) {
            Ok(data) => {
                let bytes = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
                if validate(bytes).is_ok() && accept(bytes) {
                    return Ok(true);
                }
                invalid = true;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => invalid = true,
        }
    }
    if invalid {
        Err(io::ErrorKind::InvalidData.into())
    } else {
        Ok(false)
    }
}

fn delete(path: &Path) -> io::Result<()> {
    durable::remove(&durable::suffix(path, ".recovery"))?;
    durable::remove(path)
}

fn error(e: io::Error) -> i32 {
    e.raw_os_error().unwrap_or(ERROR_INVALID_DATA as i32)
}

type Accept = extern "system" fn(*const u8, i32) -> i32;

#[unsafe(no_mangle)]
extern "system" fn rd_power_journal_load(accept: Accept) -> i32 {
    path()
        .and_then(|p| load(&p, |b| accept(b.as_ptr(), b.len() as i32) == 1))
        .map_or(-1, i32::from)
}

/// # Safety
/// The service lends its serialized, non-secret journal for this call only.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_power_journal_save(data: *const u8, len: i32) -> i32 {
    if data.is_null() || !(1..=LIMIT as i32).contains(&len) {
        return ERROR_INVALID_DATA as i32;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len as usize) };
    path()
        .and_then(|p| save(&p, bytes))
        .map_or_else(error, |_| 0)
}

// Keep both journal records until every Windows cleanup action succeeds.
// The signed host retains the registry handle and the LSA secret boundary.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(i32)]
enum Cleanup {
    Disable = 1,
    ClearSecret,
    Restore,
    ReleaseOwner,
}

fn finish(
    once: bool,
    mut apply: impl FnMut(Cleanup) -> bool,
    recover: impl FnOnce() -> u32,
    remove: impl FnOnce() -> io::Result<()>,
) -> i32 {
    if once {
        for step in [Cleanup::Disable, Cleanup::ClearSecret, Cleanup::Restore] {
            if !apply(step) {
                return ERROR_INVALID_DATA as i32;
            }
        }
        let error = recover();
        if error != 0 {
            return error as i32;
        }
        if !apply(Cleanup::ReleaseOwner) {
            return ERROR_INVALID_DATA as i32;
        }
    }
    remove().map_or_else(error, |_| 0)
}

#[unsafe(no_mangle)]
extern "system" fn rd_power_journal_finish(
    once: i32,
    apply: extern "system" fn(Cleanup) -> i32,
) -> i32 {
    if !matches!(once, 0 | 1) {
        return ERROR_INVALID_DATA as i32;
    }
    finish(
        once == 1,
        |step| apply(step) == 1,
        crate::power_execution::ensure_recovery,
        || path().and_then(|p| delete(&p)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn interrupted_cleanup_never_discards_recovery() {
        for failure in [
            Cleanup::Disable,
            Cleanup::ClearSecret,
            Cleanup::Restore,
            Cleanup::ReleaseOwner,
        ] {
            assert_ne!(finish(true, |s| s != failure, || 0, || unreachable!()), 0);
        }
        assert_eq!(finish(true, |_| true, || 5, || unreachable!()), 5);
        assert_eq!(
            finish(false, |_| unreachable!(), || unreachable!(), || Ok(())),
            0
        );
    }

    #[test]
    fn issued_replacements_preserve_pre_issue_recovery_until_cleanup() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("journal-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join(FILE);
        assert!(!load(&path, |_| true).unwrap());
        let first = r#"{"id":"0123456789abcdef0123456789abcdef","action":"restart","serviceStart":3,"values":[{"name":"DefaultUserName","kind":-1}],"issued":false}"#;
        let issued = first.replace("false", "true");
        assert!(validate(first.replace("\"kind\":-1", "\"kind\":4").as_bytes()).is_err());
        assert!(
            validate(
                first
                    .replace("\"issued\"", "\"oneTimeLogin\":true,\"issued\"")
                    .as_bytes()
            )
            .is_err()
        );
        save(&path, first.as_bytes()).unwrap();
        save(&path, issued.as_bytes()).unwrap();
        assert!(load(&path, |data| data == issued.as_bytes()).unwrap());
        assert!(load(&path, |data| data == first.as_bytes()).unwrap());
        fs::write(&path, b"{").unwrap();
        assert!(load(&path, |data| data == first.as_bytes()).unwrap());
        fs::File::create(durable::suffix(&path, ".recovery"))
            .unwrap()
            .set_len(LIMIT as u64 + 1)
            .unwrap();
        assert!(load(&path, |_| true).is_err());
        assert!(save(&path, first.replace("DefaultUserName", "Other").as_bytes()).is_err());
        delete(&path).unwrap();
        assert!(!load(&path, |_| true).unwrap());
        fs::remove_dir(root).unwrap();
    }
}
