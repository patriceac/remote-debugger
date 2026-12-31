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

/// # Safety
/// Caller provides two disjoint, writable 256-unit UTF-16 buffers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_desktop(input: *mut Name, thread: *mut Name) -> i32 {
    if input.is_null() || thread.is_null() {
        return 0;
    }
    let handle = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    let active = name(handle).unwrap_or([0; 256]);
    if !handle.is_null() {
        unsafe {
            CloseDesktop(handle);
        }
    }
    let bound = name(thread_desktop()).unwrap_or([0; 256]);
    unsafe {
        input.write(active);
        thread.write(bound);
    }
    i32::from(available(&active, &bound))
}

/// Query UOI_IO directly during desktop transitions. Opening another input
/// desktop can stall while Windows switches to the welcome screen.
/// # Safety
/// Expected is readable for length UTF-16 units.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_capture_bound(expected: *const u16, length: i32) -> i32 {
    if expected.is_null() || !(1..256).contains(&length) {
        return 0;
    }
    let handle = thread_desktop();
    let Some(actual) = name(handle) else {
        return 0;
    };
    let expected = unsafe { std::slice::from_raw_parts(expected, length as usize) };
    let same = actual
        .iter()
        .copied()
        .take_while(|&v| v != 0)
        .map(fold)
        .eq(expected.iter().copied().map(fold));
    let mut active = 0i32;
    let mut used = 0;
    i32::from(
        same && unsafe {
            GetUserObjectInformationW(
                handle,
                UOI_IO,
                (&raw mut active).cast(),
                size_of::<i32>() as u32,
                &mut used,
            )
        } != 0
            && active != 0,
    )
}

// Default and Winlogon are the only desktop names used by the receiver.
fn fold(unit: u16) -> u16 {
    if unit <= 127 {
        (unit as u8).to_ascii_lowercase() as u16
    } else {
        unit
    }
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
