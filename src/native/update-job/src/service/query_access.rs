//! Preserve custom DACL entries while restoring only inspection rights
//! for the interactive user on the fixed support service.
use super::registration::{self, wide};
use crate::checked as check;
use std::{io, ptr::null_mut, slice};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Authorization::*, *},
    System::Services::{SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS},
};

struct Local(*mut std::ffi::c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

fn with_query_access(sddl: &str) -> io::Result<Option<String>> {
    let mut descriptor = null_mut();
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl).as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    })?;
    let descriptor = Local(descriptor);
    let (mut acl, mut present) = (null_mut(), 0);
    check(unsafe { GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut 0) })?;
    if present == 0 || acl.is_null() {
        return Ok(None);
    }
    let query = SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS;
    // The Windows parser owns and validates the ACE data until descriptor drops.
    for index in 0..unsafe { (*acl).AceCount } {
        let mut ptr = null_mut();
        check(unsafe { GetAce(acl, index.into(), &mut ptr) })?;
        let header = unsafe { &*ptr.cast::<ACE_HEADER>() };
        const ACCESS_ALLOWED: u8 = 0;
        if header.AceType != ACCESS_ALLOWED || u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
            continue;
        }
        let ace = ptr.cast::<ACCESS_ALLOWED_ACE>();
        if unsafe {
            (*ace).Mask & query == query
                && IsWellKnownSid((&raw mut (*ace).SidStart).cast(), WinInteractiveSid) != 0
        } {
            return Ok(None);
        }
    }
    // Extract just the DACL, preserving custom rules and their original order.
    let (mut text, mut len) = (null_mut(), 0);
    check(unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor.0,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            &mut len,
        )
    })?;
    let _owned = Local(text.cast());
    let dacl = String::from_utf16(unsafe { slice::from_raw_parts(text, len as usize) })
        .map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(Some(format!(
        "{}(A;;CCLC;;;IU)",
        dacl.trim_end_matches('\0')
    )))
}

pub fn ensure_query_access() -> io::Result<()> {
    let result = registration::sc("sdshow")?.output()?;
    if !result.status.success() {
        return Err(io::Error::from_raw_os_error(
            result.status.code().unwrap_or(1),
        ));
    }
    let current = std::str::from_utf8(&result.stdout).map_err(|_| io::ErrorKind::InvalidData)?;
    if let Some(updated) = with_query_access(current.trim())? {
        let status = registration::sc("sdset")?.arg(updated).output()?.status;
        if !status.success() {
            return Err(io::Error::from_raw_os_error(status.code().unwrap_or(1)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interactive_access_adds_only_query_rights_once_and_preserves_custom_rules() {
        let original = "D:(D;;WP;;;IU)(A;;RP;;;LS)(A;;CCLCRPRC;;;SY)";
        let updated = with_query_access(original).unwrap().unwrap();
        assert_eq!(updated, format!("{original}(A;;CCLC;;;IU)"));
        assert_eq!(with_query_access(&updated).unwrap(), None);
    }
}
