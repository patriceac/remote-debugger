//! Machine-owned profile roots and the cache summary. Never consult a user's
//! environment or TEMP setting, including for signed-out profiles.
use std::{io, path::PathBuf, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, ERROR_UNSUPPORTED_TYPE,
        },
        Storage::FileSystem::GetDriveTypeW,
        System::{Environment::ExpandEnvironmentStringsW, Registry::*},
    },
    core::PCWSTR,
    w,
};

const PRODUCT: PCWSTR = w!("SOFTWARE\\RemoteDebugger");
const SUMMARY: PCWSTR = w!("RuntimeCache");
const PROFILES: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList");
const DRIVE_FIXED: u32 = 3;
const MAX_CHARS: usize = 32768;

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn string(parent: HKEY, path: PCWSTR, name: PCWSTR) -> io::Result<Option<String>> {
    let mut data = vec![0u16; MAX_CHARS];
    let mut bytes = size_of_val(data.as_slice()) as u32;
    let mut kind = 0;
    match unsafe {
        RegGetValueW(
            parent,
            path,
            name,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    } {
        0 => {}
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_UNSUPPORTED_TYPE => return Ok(None),
        code => return Err(io::Error::from_raw_os_error(code as i32)),
    }
    data.truncate(bytes as usize / 2);
    if bytes % 2 != 0 || data.pop() != Some(0) || data.contains(&0) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if kind == REG_EXPAND_SZ {
        data.push(0);
        let mut expanded = vec![0u16; MAX_CHARS];
        let count = unsafe {
            ExpandEnvironmentStringsW(data.as_ptr(), expanded.as_mut_ptr(), MAX_CHARS as u32)
        } as usize;
        if count == 0 {
            return Err(io::Error::last_os_error());
        }
        if count > MAX_CHARS {
            return Err(io::ErrorKind::InvalidData.into());
        }
        expanded.truncate(count - 1);
        data = expanded;
    }
    String::from_utf16(&data)
        .map(Some)
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

pub(super) fn read() -> io::Result<Option<String>> {
    string(HKEY_LOCAL_MACHINE, PRODUCT, SUMMARY)
}

pub(super) fn write(value: &str) -> io::Result<()> {
    let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
    if data.len() > MAX_CHARS || value.contains('\0') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    match unsafe {
        RegSetKeyValueW(
            HKEY_LOCAL_MACHINE,
            PRODUCT,
            SUMMARY,
            REG_SZ,
            data.as_ptr().cast(),
            size_of_val(data.as_slice()) as u32,
        )
    } {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn sid(name: &str) -> bool {
    name.strip_prefix("S-1-").is_some_and(|tail| {
        tail.contains('-')
            && tail
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn drive_root(profile: &str) -> Option<[u16; 4]> {
    let [letter, b':', b'\\', ..] = profile.as_bytes() else {
        return None;
    };
    if !letter.is_ascii_alphabetic()
        || profile[3..]
            .split(['\\', '/'])
            .any(|p| p == ".." || p.contains(':'))
    {
        return None;
    }
    Some([*letter as u16, b':' as u16, b'\\' as u16, 0])
}

pub(super) fn profile_temps() -> io::Result<Vec<PathBuf>> {
    let mut temps = Vec::new();
    let mut key = null_mut();
    match unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PROFILES, 0, KEY_READ, &mut key) } {
        0 => {}
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(temps),
        code => return Err(io::Error::from_raw_os_error(code as i32)),
    }
    let profiles = Key(key);
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut count = name.len() as u32;
        match unsafe {
            RegEnumKeyExW(
                profiles.0,
                index,
                name.as_mut_ptr(),
                &mut count,
                std::ptr::null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        } {
            0 => {}
            ERROR_NO_MORE_ITEMS => break,
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
        if !sid(&String::from_utf16_lossy(&name[..count as usize])) {
            continue;
        }
        if let Some(profile) = string(profiles.0, name.as_ptr(), w!("ProfileImagePath"))?
            && let Some(root) = drive_root(&profile)
            && unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED
        {
            temps.push(PathBuf::from(profile).join(r"AppData\Local\Temp"));
        }
    }
    Ok(temps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sid_keys_and_absolute_local_profile_paths() {
        assert!(sid("S-1-5-21-99"));
        assert!(!sid("S-1-5-21-99.bak"));
        assert!(!sid("S-1-5--99"));
        assert!(drive_root(r"C:\Users\Renée").is_some());
        for invalid in [
            r"\\server\users",
            r"\\?\C:\Users",
            r"C:relative",
            r"C:\Users\..\Other",
        ] {
            assert!(drive_root(invalid).is_none());
        }
    }
}
