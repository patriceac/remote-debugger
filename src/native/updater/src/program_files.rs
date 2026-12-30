//! Resolve the native Program Files directory without loading the interactive
//! shell into the service. Only administrator-managed, literal HKLM values
//! are accepted. The verified image location must still match in Install::open.
use std::{io, path::PathBuf};
use windows_sys::{Win32::System::Registry::*, core::w};

fn local_path(wide: &[u16]) -> io::Result<PathBuf> {
    let invalid = io::ErrorKind::InvalidData;
    let path = String::from_utf16(wide.strip_suffix(&[0]).ok_or(invalid)?).map_err(|_| invalid)?;
    if !matches!(
        path.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
    ) || path[3..].split('\\').any(|part| {
        part.is_empty()
            || part.ends_with(['.', ' '])
            || part.contains(['/', ':', '%', '"', '<', '>', '|', '?', '*'])
            || part.chars().any(char::is_control)
    }) {
        return Err(invalid.into());
    }
    Ok(PathBuf::from(path))
}

pub fn program_files() -> io::Result<PathBuf> {
    if !cfg!(target_pointer_width = "64") {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let read = |name| {
        let mut value = [0u16; 260];
        let mut bytes = size_of_val(&value) as u32;
        // The name is a static UTF-16 literal. Never expand environment
        // variables, consult the user profile, or follow WOW64 redirection.
        let result = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion"),
                name,
                RRF_SUBKEY_WOW6464KEY | RRF_RT_REG_SZ | RRF_NOEXPAND,
                std::ptr::null_mut(),
                value.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
        if bytes % 2 != 0 || bytes as usize > size_of_val(&value) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        local_path(&value[..bytes as usize / 2])
    };
    let root = read(w!("ProgramFilesDir"))?;
    let native = read(w!("ProgramW6432Dir"))?;
    if !root.as_os_str().eq_ignore_ascii_case(native.as_os_str()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr::null_mut};
    use windows_sys::Win32::UI::Shell::{CSIDL_PROGRAM_FILES, SHGetFolderPathW};

    #[test]
    fn native_directory_matches_the_previous_shell_resolver() {
        let mut path = [0u16; 260];
        let result = unsafe {
            SHGetFolderPathW(
                null_mut(),
                CSIDL_PROGRAM_FILES as i32,
                null_mut(),
                0,
                path.as_mut_ptr(),
            )
        };
        assert_eq!(result, 0);
        let end = path.iter().position(|v| *v == 0).unwrap();
        assert_eq!(
            program_files().unwrap(),
            PathBuf::from(OsString::from_wide(&path[..end]))
        );
    }

    #[test]
    fn rejects_redirects_and_ambiguous_values() {
        let parse = |s: &str| local_path(&s.encode_utf16().chain([0]).collect::<Vec<_>>());
        assert_eq!(
            parse(r"D:\Program Files").unwrap(),
            PathBuf::from(r"D:\Program Files")
        );
        for value in [
            r"C:",
            r"C:\",
            r"\\host\app",
            r"\\?\C:\app",
            r"C:/root",
            r"C:\..\app",
            r"C:\app. ",
            r"C:\dir\\name",
            r"C:\app:stream",
            r"C:\%PROFILE%",
            "C:\\one\0two",
        ] {
            assert!(parse(value).is_err(), "{value}");
        }
        assert!(local_path(&[1, 2]).is_err());
    }
}
