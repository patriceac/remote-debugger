//! Preserve the DACL of each protected target across replacement and recovery.
#[path = "acl.rs"]
mod acl;
use crate::{
    checked, require,
    storage::{self, Paths},
    wide,
};
pub use acl::Local as PipeSecurity;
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
    Storage::FileSystem::{CreateDirectoryW, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ},
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

pub fn pipe_security(sid: &str) -> io::Result<PipeSecurity> {
    valid_sid(sid)?;
    // Deny Network before all grants. No client receives CREATE_PIPE_INSTANCE.
    descriptor(&format!("D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;0x12019B;;;{sid})"))
}

pub(crate) fn user(token: HANDLE) -> io::Result<String> {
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
    unsafe {
        checked(ProcessIdToSessionId(std::process::id(), &mut session))?;
    }
    if session != 0 || current_user()? != "S-1-5-18" {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

pub fn current_user() -> io::Result<String> {
    let mut value = null_mut();
    unsafe {
        checked(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut value,
        ))?;
        let token = OwnedHandle::from_raw_handle(value);
        user(token.as_raw_handle())
    }
}

pub struct Registration {
    pub config: Value,
    pub sid: String,
}
impl Registration {
    pub fn read(paths: &Paths, pin: &str) -> io::Result<Self> {
        for path in [paths.config(), &paths.data.join("platform.json")] {
            if let Ok(user) = Self::at(paths, pin, path) {
                return Ok(user);
            }
        }
        Err(io::ErrorKind::InvalidData.into())
    }

    /// During an installer transaction only the specified live or saved
    /// configuration is authoritative. Never fall back to a repair copy.
    pub fn at(paths: &Paths, pin: &str, path: &Path) -> io::Result<Self> {
        let config: Value = storage::json(path)?;
        require(
            config["registeredApplicationPath"]
                .as_str()
                .is_some_and(|s| {
                    Path::new(s)
                        .as_os_str()
                        .eq_ignore_ascii_case(paths.app().as_os_str())
                })
                && config["publisherThumbprint"] == pin
                && (config["protocolVersion"] == 1 || config["protocolVersion"] == "1"),
        )?;
        let sid = config["registeredUserSid"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidData)?;
        valid_sid(sid)?;
        Ok(Self {
            sid: sid.to_owned(),
            config,
        })
    }

    /// Restore the registered user's read-only grant even if the damaged
    /// configuration has been removed or its ACL has changed.
    pub fn restore(&self, paths: &Paths) -> io::Result<()> {
        let tmp = storage::suffix(paths.config(), ".restore");
        storage::write(&tmp, &self.config)?;
        acl::set_reader(&tmp, &self.sid)?;
        storage::replace(&tmp, paths.config())
    }
}

fn directory_acl(read_sid: Option<&str>) -> io::Result<Local> {
    let mut sddl = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)".to_owned();
    if let Some(sid) = read_sid {
        valid_sid(sid)?;
        sddl.push_str(&format!("(A;OICI;FRFX;;;{sid})"));
    }
    descriptor(&sddl)
}

pub fn directory(path: &Path, read_sid: Option<&str>) -> io::Result<()> {
    storage::safe(path)?;
    if path.try_exists()? {
        return require(path.is_dir());
    }
    let security = directory_acl(read_sid)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0,
        bInheritHandle: 0,
    };
    unsafe { checked(CreateDirectoryW(wide(path).as_ptr(), &attributes)) }
}

/// First enrollment also secures an existing installer-created directory.
/// Ordinary updates use directory() to preserve established access grants.
pub fn secure_directory(path: &Path, read_sid: Option<&str>) -> io::Result<()> {
    directory(path, read_sid)?;
    apply(path, &directory_acl(read_sid)?)
}

/// Add only the non-inheriting interactive desktop grant. Leave the existing
/// owner, other accounts and all service and update subdirectories untouched.
pub fn permit_interactive(path: &Path, execute: bool) -> io::Result<()> {
    storage::safe(path)?;
    let path = wide(path);
    unsafe {
        let (mut original, mut descriptor, mut sid) = (null_mut(), null_mut(), null_mut());
        win32(GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut original,
            null_mut(),
            &mut descriptor,
        ))?;
        let _owned = Local(descriptor);
        require(!original.is_null())?;
        checked(ConvertStringSidToSidW(wide("S-1-5-4").as_ptr(), &mut sid))?;
        let _sid = Local(sid);
        let access = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_GENERIC_READ
                | if execute { FILE_GENERIC_EXECUTE } else { 0 },
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: 0,
            Trustee: TRUSTEE_W {
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: sid.cast(),
                ..Default::default()
            },
        };
        let mut acl = null_mut();
        win32(SetEntriesInAclW(1, &access, original, &mut acl))?;
        let _acl = Local(acl.cast());
        win32(SetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl,
            null_mut(),
        ))
    }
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
    fn pipe_descriptors_require_a_canonical_sid() {
        for sid in ["S-1-5-18", "S-1-5-4", "S-1-5-21-555"] {
            let pipe = pipe_security(sid).unwrap();
            assert_ne!(unsafe { IsValidSecurityDescriptor(pipe.as_ptr()) }, 0);
        }
        assert!(pipe_security("SY").is_err());
        assert!(pipe_security("S-1-5-4)(A;;GA;;;WD").is_err());
    }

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
