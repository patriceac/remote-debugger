//! Read Windows version resources. Callers handle file pinning and publisher checks.
use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut, slice};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};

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

pub(crate) struct VersionInfo {
    data: Vec<u32>,
    language: u16,
    code_page: u16,
}

impl VersionInfo {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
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

    pub(crate) fn query(&self, key: &str, binary: bool) -> io::Result<&[u16]> {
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

    pub(crate) fn string(&self, label: &str) -> io::Result<String> {
        let key = format!(
            r"\StringFileInfo\{:04x}{:04x}\{label}",
            self.language, self.code_page
        );
        let s = self.query(&key, false)?;
        String::from_utf16(s.strip_suffix(&[0]).unwrap_or(s))
            .map_err(|_| io::ErrorKind::InvalidData.into())
    }

    pub(crate) fn signed_file_version(&self) -> io::Result<String> {
        let label = self.string("FileVersion")?;
        check_version(&label, self.query(r"\", true)?)?;
        Ok(label)
    }
}

// The installer uses the numeric VS_FIXEDFILEINFO version. A signed update
// must identify the same release through its localized FileVersion string.
fn check_version(label: &str, fixed: &[u16]) -> io::Result<()> {
    require(fixed.len() >= 26 && fixed[..2] == [0x04bd, 0xfeef])?;
    require(version(label)? == [fixed[5], fixed[4], fixed[7], fixed[6]].map(u32::from))
}

#[test]
fn signed_version_requires_the_numeric_release_including_revision() {
    let mut fixed = [0; 26];
    fixed[..8].copy_from_slice(&[0x04bd, 0xfeef, 0, 1, 12, 0, 0, 7]);
    assert!(check_version("0.12.7", &fixed).is_ok());
    assert!(check_version("0.12.8.0", &fixed).is_err());
    fixed[6] = 1;
    assert!(check_version("0.12.7", &fixed).is_err());
    assert!(check_version("0.12.7.1", &fixed).is_ok());
    assert!(check_version("0.12.7.1", &fixed[..7]).is_err());
}
