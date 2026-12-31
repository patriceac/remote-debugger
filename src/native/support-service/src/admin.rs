// The installed host reads membership and deny-only claims from the actual
// console token, never the controller. Only a UAC-filtered administrator has
// the limited-token exception. Unknown elevation types are always denied.
pub(crate) fn admin_role(elevation: i32, member: i32, deny_only: i32) -> i32 {
    i32::from(matches!(
        (elevation, member, deny_only),
        (1 | 2, 1, 0) | (3, 0, 1)
    ))
}

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::{Foundation::HANDLE, Security::*};

fn field(token: HANDLE, kind: TOKEN_INFORMATION_CLASS) -> Option<i32> {
    let (mut value, mut written) = (0i32, 0);
    let ok = unsafe { GetTokenInformation(token, kind, (&raw mut value).cast(), 4, &mut written) };
    (ok != 0 && written == 4).then_some(value)
}

fn filtered_admin(token: HANDLE) -> bool {
    const DENY_ONLY: u32 = 0x10; // SE_GROUP_USE_FOR_DENY_ONLY
    let mut bytes = 0;
    unsafe {
        GetTokenInformation(token, TokenGroups, null_mut(), 0, &mut bytes);
        if !(size_of::<TOKEN_GROUPS>()..=1_048_576).contains(&(bytes as usize)) {
            return false;
        }
        // TOKEN_GROUPS has a variable-length, pointer-aligned array.
        let mut data = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        let mut written = 0;
        if GetTokenInformation(
            token,
            TokenGroups,
            data.as_mut_ptr().cast(),
            bytes,
            &mut written,
        ) == 0
            || written > bytes
            || (written as usize) < size_of::<TOKEN_GROUPS>()
        {
            return false;
        }
        let groups = &*data.as_ptr().cast::<TOKEN_GROUPS>();
        let count = groups.GroupCount as usize;
        if count
            > (written as usize - std::mem::offset_of!(TOKEN_GROUPS, Groups))
                / size_of::<SID_AND_ATTRIBUTES>()
        {
            return false;
        }
        let entries = std::slice::from_raw_parts(
            data.as_ptr()
                .byte_add(std::mem::offset_of!(TOKEN_GROUPS, Groups))
                .cast::<SID_AND_ATTRIBUTES>(),
            count,
        );
        entries.iter().any(|entry| {
            entry.Attributes & DENY_ONLY != 0
                && IsWellKnownSid(entry.Sid, WinBuiltinAdministratorsSid) != 0
        })
    }
}

// Read membership from the duplicated identity, never from the service thread.
fn membership(token: &OwnedHandle, kind: WELL_KNOWN_SID_TYPE) -> Option<bool> {
    let mut sid = [0u32; 20];
    let mut size = size_of_val(&sid) as u32;
    let mut member = 0;
    unsafe {
        if CreateWellKnownSid(kind, null_mut(), sid.as_mut_ptr().cast(), &mut size) == 0
            || CheckTokenMembership(token.as_raw_handle(), sid.as_mut_ptr().cast(), &mut member)
                == 0
        {
            return None;
        }
    }
    Some(member != 0)
}

pub(super) fn console_admin(session: i32, sid: &str) -> bool {
    use crate::wts::{rd_console_active, user_token};
    if session <= 0 || !(1..=256).contains(&sid.len()) || rd_console_active() != session as u32 {
        return false;
    }
    if sid == "S-1-5-7" {
        return false;
    }
    let Ok(token) = user_token(session, sid) else {
        return false;
    };
    admin_token(token.as_raw_handle(), session) == 1 && rd_console_active() == session as u32
}

/// Interactive maintenance is limited to the caller's own unlocked desktop.
/// A service token, elevated process or disconnected session cannot qualify.
pub fn interactive_admin() -> bool {
    use crate::{
        user_context::standard_token_sid,
        wts::{rd_console_active, rd_console_locked},
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut raw) }
        == 0
    {
        return false;
    }
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let Some(session @ 1..) = field(token.as_raw_handle(), TokenSessionId) else {
        return false;
    };
    rd_console_active() == session as u32
        && standard_token_sid(&token).is_some()
        && admin_token(token.as_raw_handle(), session) == 1
        && rd_console_locked(session) == 0
        && rd_console_active() == session as u32
}

// The caller lends the actual console token for this call. Never fall back to
// checking the service's own token if any observation fails.
fn admin_token(token: HANDLE, session: i32) -> i32 {
    if token.is_null()
        || session < 0
        || (session != 0 && field(token, TokenSessionId) != Some(session))
    {
        return 0;
    }
    let Some(kind @ 1..=3) = field(token, TokenElevationType) else {
        return 0;
    };
    unsafe {
        let mut raw = null_mut();
        if DuplicateToken(token, SecurityIdentification, &mut raw) == 0 {
            return 0;
        }
        let copy = OwnedHandle::from_raw_handle(raw);
        if membership(&copy, WinAuthenticatedUserSid) != Some(true) {
            return 0;
        }
        let Some(member) = membership(&copy, WinBuiltinAdministratorsSid) else {
            return 0;
        };
        admin_role(
            kind,
            i32::from(member),
            i32::from(kind == 3 && filtered_admin(token)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_handle_cannot_fall_back_to_service_membership() {
        assert_eq!(admin_token(null_mut(), 0), 0);
        assert_eq!(admin_token(null_mut(), 1), 0);
        assert!(!console_admin(0, ""));
    }
}
