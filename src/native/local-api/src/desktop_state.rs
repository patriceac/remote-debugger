//! Read-only checks on the caller's thread. Never switch desktops or acquire
//! access beyond reading the input desktop's name.
use windows_sys::Win32::System::{StationsAndDesktops::*, Threading::GetCurrentThreadId};

type Name = [u16; 256];

fn name(handle: HDESK) -> Option<Name> {
    let mut name = [0; 256];
    let mut bytes = 0;
    if handle.is_null()
        || unsafe {
            GetUserObjectInformationW(
                handle,
                UOI_NAME,
                name.as_mut_ptr().cast(),
                size_of_val(&name) as u32,
                &mut bytes,
            )
        } == 0
        || bytes < 4
        || bytes > size_of::<Name>() as u32
        || bytes % 2 != 0
        || name[bytes as usize / 2 - 1] != 0
        || name[0] == 0
    {
        return None;
    }
    Some(name)
}

fn thread_desktop() -> HDESK {
    unsafe { GetThreadDesktop(GetCurrentThreadId()) }
}

fn available(input: &Name, thread: &Name) -> bool {
    input[0] != 0 && input == thread
}

pub(crate) fn default_desktop() -> bool {
    let handle = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    let active = name(handle).unwrap_or([0; 256]);
    if !handle.is_null() {
        unsafe {
            CloseDesktop(handle);
        }
    }
    let bound = name(thread_desktop()).unwrap_or([0; 256]);
    available(&active, &bound) && active[..8].iter().copied().eq("Default\0".encode_utf16())
}

/// UOI_IO avoids acquiring another desktop during a Windows transition.
pub fn bound_to_default() -> bool {
    default_activity() == Some(true)
}

/// Only an explicit inactive result indicates a desktop switch. A failed
/// query or a thread bound elsewhere cannot safely preserve a connection.
pub(crate) fn default_activity() -> Option<bool> {
    let handle = thread_desktop();
    let actual = name(handle)?;
    let same = actual[..8].iter().copied().eq("Default\0".encode_utf16());
    let mut active = 0i32;
    let mut used = 0;
    (same
        && unsafe {
            GetUserObjectInformationW(
                handle,
                UOI_IO,
                (&raw mut active).cast(),
                size_of::<i32>() as u32,
                &mut used,
            )
        } != 0
        && used == size_of::<i32>() as u32)
        .then_some(active != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unavailable_or_different_desktops_never_match() {
        let missing = [0; 256];
        let mut user = missing;
        user[..7].copy_from_slice(&"Default".encode_utf16().collect::<Vec<_>>());
        let mut other = user;
        other[0] = b'd' as u16;
        assert!(available(&user, &user));
        assert!(!available(&missing, &missing));
        assert!(!available(&user, &other));
    }
}
