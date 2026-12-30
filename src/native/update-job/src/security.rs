//! Preserve the DACL of each protected target across replacement and recovery.
#[path = "acl.rs"]
mod acl;
use crate::{
    checked, require,
    storage::{self, Paths},
    wide,
};
use acl::{Local, apply, descriptor, sid_text, valid_sid, win32};
use serde_json::Value;
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Security::{Authorization::*, *},
    Storage::FileSystem::CreateDirectoryW,
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

pub fn user(token: HANDLE) -> io::Result<String> {
    #[repr(C)]
    struct Identity {
        user: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    unsafe {
        let mut identity: Identity = std::mem::zeroed();
        checked(GetTokenInformation(
            token,
            TokenUser,
            (&raw mut identity).cast(),
            size_of::<Identity>() as u32,
            &mut 0,
        ))?;
        sid_text(identity.user.User.Sid)
    }
}

pub fn require_system() -> io::Result<()> {
    let mut session = u32::MAX;
    let mut process_token = null_mut();
    unsafe {
        checked(ProcessIdToSessionId(std::process::id(), &mut session))?;
        checked(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut process_token,
        ))?;
        let token = OwnedHandle::from_raw_handle(process_token);
        if session != 0 || user(token.as_raw_handle())? != "S-1-5-18" {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

pub struct Registration {
    pub config: Value,
    pub sid: String,
}
impl Registration {
    pub fn read(paths: &Paths, pin: &str) -> io::Result<Self> {
        for path in [paths.config(), &paths.data.join("platform.json")] {
            let Ok(config) = storage::json::<Value>(path) else {
                continue;
            };
            if !config["registeredApplicationPath"]
                .as_str()
                .is_some_and(|s| {
                    Path::new(s)
                        .as_os_str()
                        .eq_ignore_ascii_case(paths.app().as_os_str())
                })
                || config["publisherThumbprint"] != pin
                || (config["protocolVersion"] != 1 && config["protocolVersion"] != "1")
            {
                continue;
            }
            if let Some(sid) = config["registeredUserSid"].as_str()
                && valid_sid(sid).is_ok()
            {
                return Ok(Self {
                    sid: sid.to_owned(),
                    config,
                });
            }
        }
        Err(io::ErrorKind::InvalidData.into())
    }
}

pub fn directory(path: &Path, read_sid: Option<&str>) -> io::Result<()> {
    storage::safe(path)?;
    if path.try_exists()? {
        return require(path.is_dir());
    }
    let mut sddl = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)".to_owned();
    if let Some(sid) = read_sid {
        valid_sid(sid)?;
        sddl.push_str(&format!("(A;OICI;FRFX;;;{sid})"));
    }
    let security = descriptor(&sddl)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0,
        bInheritHandle: 0,
    };
    unsafe { checked(CreateDirectoryW(wide(path).as_ptr(), &attributes)) }
}

fn dacl(path: &Path) -> io::Result<Option<Local>> {
    let mut sd = null_mut();
    unsafe {
        win32(GetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        ))?;
        let sd = Local(sd);
        let mut control = 0;
        checked(GetSecurityDescriptorControl(sd.0, &mut control, &mut 0))?;
        Ok((control & SE_DACL_PROTECTED != 0).then_some(sd))
    }
}

pub fn replace(tmp: &Path, dest: &Path, registered_sid: Option<&str>) -> io::Result<()> {
    storage::safe(tmp)?;
    storage::safe(dest)?;
    if dest.try_exists()? {
        if let Some(sd) = dacl(dest)? {
            apply(tmp, &sd)?;
        }
    } else if let Some(sid) = registered_sid {
        acl::set_reader(tmp, sid)?;
    }
    storage::replace(tmp, dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_configuration_keeps_its_dacl() {
        let fixture = storage::Fixture::new();
        let path = fixture.paths.config();
        storage::save(path, b"before").unwrap();
        let acl = descriptor("D:P(A;;FA;;;OW)(A;;FA;;;BA)(A;;FA;;;SY)").unwrap();
        apply(path, &acl).unwrap();
        assert!(dacl(path).unwrap().is_some());
        let tmp = storage::suffix(path, ".upgrade");
        storage::save(&tmp, b"after").unwrap();
        replace(&tmp, path, None).unwrap();
        assert!(dacl(path).unwrap().is_some());
        assert_eq!(storage::read(path, 8).unwrap(), b"after");
        assert!(valid_sid("SY").is_err());
        assert!(valid_sid("S-1-5-18").is_ok());
    }
}
