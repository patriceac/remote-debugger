//! Protected file ACLs shared by the updater and support service.
use std::{
    ffi::OsStr,
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Authorization::*, *},
};

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

fn checked(ok: i32) -> io::Result<()> {
    (ok != 0).then_some(()).ok_or_else(io::Error::last_os_error)
}

pub struct Local(pub(super) *mut std::ffi::c_void);
impl Local {
    pub fn as_ptr(&self) -> *mut std::ffi::c_void {
        self.0
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

pub(super) fn win32(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

pub(super) fn sid_text(sid: PSID) -> io::Result<String> {
    let mut raw = null_mut();
    unsafe {
        checked(ConvertSidToStringSidW(sid, &mut raw))?;
        let _owned = Local(raw.cast());
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(raw, len))
            .map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

pub(super) fn valid_sid(value: &str) -> io::Result<()> {
    let mut sid = null_mut();
    unsafe {
        checked(ConvertStringSidToSidW(wide(value).as_ptr(), &mut sid))?;
    }
    let sid = Local(sid);
    (sid_text(sid.0)? == value)
        .then_some(())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

pub(super) fn descriptor(sddl: &str) -> io::Result<Local> {
    let mut d = null_mut();
    unsafe {
        checked(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl).as_ptr(),
            SDDL_REVISION_1,
            &mut d,
            null_mut(),
        ))?;
    }
    Ok(Local(d))
}

pub(super) fn apply(path: &Path, sd: &Local) -> io::Result<()> {
    let mut present = 0;
    let mut acl = null_mut();
    unsafe {
        checked(GetSecurityDescriptorDacl(
            sd.0,
            &mut present,
            &mut acl,
            &mut 0,
        ))?;
        if present == 0 || acl.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        win32(SetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl,
            null(),
        ))
    }
}

/// Replace any prior reader on a validated file. Never inherit additional grants.
pub(super) fn set_reader(path: &Path, sid: &str) -> io::Result<()> {
    valid_sid(sid)?;
    let sd = descriptor(&format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{sid})"))?;
    apply(path, &sd)
}
