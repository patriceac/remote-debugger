//! Reviewed per-user command lines and same-session application checks.
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
            ERROR_UNSUPPORTED_TYPE, INVALID_HANDLE_VALUE,
        },
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        System::{
            Diagnostics::ToolHelp::*, Registry::*, RemoteDesktop::ProcessIdToSessionId,
            SystemInformation::GetSystemDirectoryW, Threading::*,
        },
    },
    core::PCWSTR,
    w,
};

fn starts_with(text: &[u16], prefix: &[u16]) -> bool {
    let len = prefix.len() as i32;
    text.len() >= prefix.len()
        && unsafe { CompareStringOrdinal(text.as_ptr(), len, prefix.as_ptr(), len, 1) }
            == CSTR_EQUAL
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn value(key: &Key, subkey: &[u16], field: PCWSTR) -> io::Result<Vec<u16>> {
    let mut buffer = vec![0u16; 32768];
    let mut bytes = size_of_val(buffer.as_slice()) as u32;
    match unsafe {
        RegGetValueW(
            key.0,
            subkey.as_ptr(),
            field,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    } {
        0 => {}
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_UNSUPPORTED_TYPE => {
            return Ok(Vec::new());
        }
        code => return Err(io::Error::from_raw_os_error(code as i32)),
    }
    buffer.truncate(bytes as usize / 2);
    if !bytes.is_multiple_of(2) || buffer.pop() != Some(0) || buffer.contains(&0) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(buffer)
}

fn install_roots(name: &[u16]) -> io::Result<Vec<Vec<u16>>> {
    let mut roots = Vec::new();
    let mut raw = null_mut();
    let uninstall = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall");
    match unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, uninstall, 0, KEY_READ, &mut raw) } {
        0 => {}
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(roots),
        code => return Err(io::Error::from_raw_os_error(code as i32)),
    }
    let key = Key(raw);
    for index in 0.. {
        let mut subkey = [0u16; 256];
        let mut len = subkey.len() as u32;
        match unsafe {
            RegEnumKeyExW(
                key.0,
                index,
                subkey.as_mut_ptr(),
                &mut len,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        } {
            0 => {}
            ERROR_NO_MORE_ITEMS => break,
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
        if !starts_with(&value(&key, &subkey, w!("DisplayName"))?, name) {
            continue;
        }
        let mut root = value(&key, &subkey, w!("InstallLocation"))?;
        if Path::new(&OsString::from_wide(&root)).is_absolute() {
            while root
                .last()
                .is_some_and(|&c| c == b'\\' as u16 || c == b'/' as u16)
            {
                root.pop();
            }
            root.push(b'\\' as u16);
            root.shrink_to_fit();
            roots.push(root);
        }
    }
    Ok(roots)
}

fn running_under(pid: u32, roots: &[Vec<u16>], image: &mut [u16]) -> bool {
    if roots.is_empty() {
        return false;
    }
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw.is_null() {
            return false; // Protected process, or already exited.
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        let mut len = image.len() as u32;
        QueryFullProcessImageNameW(handle.as_raw_handle(), 0, image.as_mut_ptr(), &mut len) != 0
            && roots
                .iter()
                .any(|root| starts_with(&image[..len as usize], root))
    }
}

pub(super) fn in_use(name: &str) -> io::Result<bool> {
    let name: Vec<_> = name.encode_utf16().collect();
    let roots = install_roots(&name)?;
    let mut image = vec![0u16; 32768];
    let mut session = 0;
    unsafe {
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0 {
            return Err(io::Error::last_os_error());
        }
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
        while more != 0 {
            let mut other = 0;
            let pid = entry.th32ProcessID;
            if ProcessIdToSessionId(pid, &mut other) != 0 && other == session {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = &entry.szExeFile[..len];
                let suffix = (*b".exe").map(u16::from);
                let stem = if len > 4 && starts_with(&exe[len - 4..], &suffix) {
                    &exe[..len - 4]
                } else {
                    exe
                };
                if (stem.len() == name.len() && starts_with(stem, &name))
                    || running_under(pid, &roots, &mut image)
                {
                    return Ok(true);
                }
            }
            more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
            return Err(error);
        }
    }
    Ok(false)
}

fn msiexec() -> io::Result<PathBuf> {
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let mut elevated = 0u32;
        match unsafe {
            RegGetValueW(
                hive,
                w!("Software\\Policies\\Microsoft\\Windows\\Installer"),
                w!("AlwaysInstallElevated"),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&raw mut elevated).cast(),
                &mut 4,
            )
        } {
            0 if elevated != 0 => return Err(io::ErrorKind::PermissionDenied.into()),
            0 | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => {}
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
    let mut buffer = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..len])).join("msiexec.exe"))
}

pub(super) fn setup(kind: &str, file: &Path) -> io::Result<Command> {
    let ext = if kind == "msi" { "msi" } else { "exe" };
    if !file
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case(ext))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = file
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut cmd = Command::new(if kind == "msi" {
        msiexec()?
    } else {
        file.to_owned()
    });
    cmd.current_dir(dir).creation_flags(CREATE_NO_WINDOW);
    match kind {
        "inno" => cmd.args([
            "/CURRENTUSER",
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/NOCLOSEAPPLICATIONS",
            "/NORESTARTAPPLICATIONS",
            "/SP-",
        ]),
        "nsis" => cmd.arg("/S"),
        "msi" => cmd.arg("/i").arg(file).args([
            "/qn",
            "/norestart",
            "ALLUSERS=2",
            "MSIINSTALLPERUSER=1",
            "REBOOT=ReallySuppress",
            "MSIRESTARTMANAGERCONTROL=Disable",
            "MSIDISABLERMRESTART=1",
        ]),
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fixed_per_user_switches_are_accepted() {
        let file = Path::new(r"C:\Example App\setup.exe");
        let cmd = setup("inno", file).unwrap();
        assert_eq!(cmd.get_program(), file);
        assert_eq!(cmd.get_current_dir(), file.parent());
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "/CURRENTUSER",
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/NOCLOSEAPPLICATIONS",
                "/NORESTARTAPPLICATIONS",
                "/SP-",
            ]
        );
        assert_eq!(
            setup("nsis", file).unwrap().get_args().collect::<Vec<_>>(),
            ["/S"]
        );
        assert!(setup("custom", file).is_err());
    }
}
