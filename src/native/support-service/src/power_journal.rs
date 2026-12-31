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
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_MORE_DATA},
        System::Registry::*,
        UI::Shell::{CSIDL_COMMON_APPDATA, SHGetFolderPathW},
    },
    core::PCWSTR,
    w,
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

const OWNER: PCWSTR = w!("RemoteDebuggerOneTimeSignIn");

// Only the fixed-width marker written by this broker authorizes orphan cleanup.
fn owned(marker: &[u16]) -> bool {
    let id = marker.strip_suffix(&[0]).unwrap_or(marker);
    id.len() == 32 && id.iter().all(|&c| c < 128 && (c as u8).is_ascii_hexdigit())
}

fn check_owner(key: HKEY) -> Result<bool, u32> {
    let mut marker = [0u16; 33];
    let mut bytes = size_of_val(&marker) as u32;
    let mut kind = 0;
    match unsafe {
        RegQueryValueExW(
            key,
            OWNER,
            std::ptr::null(),
            &mut kind,
            marker.as_mut_ptr().cast(),
            &mut bytes,
        )
    } {
        0 => Ok(kind == REG_SZ && bytes.is_multiple_of(2) && owned(&marker[..bytes as usize / 2])),
        ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA => Ok(false),
        code => Err(code),
    }
}

fn disable(key: HKEY) -> u32 {
    let off = [b'0' as u16, 0];
    unsafe {
        let code = RegSetValueExW(
            key,
            w!("AutoAdminLogon"),
            0,
            REG_SZ,
            off.as_ptr().cast(),
            size_of_val(&off) as u32,
        );
        if code != 0 {
            return code;
        }
        RegFlushKey(key)
    }
}

fn remove_value(key: HKEY, name: PCWSTR) -> u32 {
    match unsafe { RegDeleteValueW(key, name) } {
        ERROR_FILE_NOT_FOUND => 0,
        code => code,
    }
}

// Keep both journal records until every Windows cleanup action succeeds.
// The signed host lends the open key and retains the LSA secret boundary.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(i32)]
enum Cleanup {
    ClearSecret = 1,
    Restore,
    Disable,
    RemoveCount,
    ReleaseOwner,
    Recover,
    RemoveJournal,
}

fn finish(
    mode: i32,
    owner: impl FnOnce() -> Result<bool, u32>,
    mut apply: impl FnMut(Cleanup) -> u32,
) -> i32 {
    use Cleanup::*;
    let plan: &[Cleanup] = match mode {
        0 => &[RemoveJournal],
        1 => &[
            Disable,
            ClearSecret,
            Restore,
            Recover,
            ReleaseOwner,
            RemoveJournal,
        ],
        2 => match owner() {
            Ok(true) => &[Disable, ClearSecret, RemoveCount, ReleaseOwner, Recover],
            Ok(false) => return 0,
            Err(code) => return code as i32,
        },
        _ => return ERROR_INVALID_DATA as i32,
    };
    for &step in plan {
        let code = apply(step);
        if code != 0 {
            return code as i32;
        }
    }
    0
}

#[unsafe(no_mangle)]
extern "system" fn rd_power_journal_finish_v2(
    mode: i32,
    key: HKEY,
    apply: extern "system" fn(Cleanup) -> i32,
) -> i32 {
    if key.is_null() != (mode == 0) {
        return ERROR_INVALID_DATA as i32;
    }
    finish(
        mode,
        || check_owner(key),
        |step| match step {
            Cleanup::Disable => disable(key),
            Cleanup::ClearSecret | Cleanup::Restore => {
                if apply(step) == 1 {
                    0
                } else {
                    ERROR_INVALID_DATA
                }
            }
            Cleanup::RemoveCount => remove_value(key, w!("AutoLogonCount")),
            Cleanup::ReleaseOwner => remove_value(key, OWNER),
            Cleanup::Recover => crate::power_execution::ensure_recovery(),
            Cleanup::RemoveJournal => path()
                .and_then(|p| delete(&p))
                .map_or_else(|e| error(e) as u32, |_| 0),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn interrupted_cleanup_never_discards_recovery() {
        use Cleanup::*;
        for (mode, expected) in [
            (0, &[RemoveJournal][..]),
            (
                1,
                &[
                    Disable,
                    ClearSecret,
                    Restore,
                    Recover,
                    ReleaseOwner,
                    RemoveJournal,
                ],
            ),
            (
                2,
                &[Disable, ClearSecret, RemoveCount, ReleaseOwner, Recover],
            ),
        ] {
            for end in 0..=expected.len() {
                let mut seen = Vec::new();
                let code = finish(
                    mode,
                    || Ok(true),
                    |step| {
                        seen.push(step);
                        if seen.len() == end + 1 { 5 } else { 0 }
                    },
                );
                assert_eq!(seen, expected[..(end + 1).min(expected.len())]);
                assert_eq!(code, if end == expected.len() { 0 } else { 5 });
            }
        }
    }

    #[test]
    fn orphan_cleanup_requires_a_valid_owner() {
        let mut id: Vec<_> = "0123456789abcdef0123456789ABCDEF".encode_utf16().collect();
        assert!(owned(&id));
        id.push(0);
        assert!(owned(&id));
        id[0] = 0x0130;
        assert!(!owned(&id));
        assert!(!owned(&id[1..]));
        assert_eq!(finish(2, || Ok(false), |_| unreachable!()), 0);
        assert_eq!(finish(2, || Err(5), |_| unreachable!()), 5);
        assert_ne!(finish(3, || unreachable!(), |_| unreachable!()), 0);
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
