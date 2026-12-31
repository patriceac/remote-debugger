//! Wait for the launching process only while its PID and creation time match.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::{Foundation::*, System::Threading::*};

fn same_process(start: FILETIME, expected: i64) -> bool {
    let ticks = ((start.dwHighDateTime as u64) << 32) | u64::from(start.dwLowDateTime);
    ticks
        .checked_add(504_911_232_000_000_000)
        .is_some_and(|start| u64::try_from(expected) == Ok(start))
}

pub(super) fn wait_parent(pid: i32, expected: i64) -> u32 {
    if pid <= 0 {
        return 0;
    }
    // SAFETY: creation time and wait use the same owned process handle.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid as u32,
        );
        if handle.is_null() {
            return match GetLastError() {
                ERROR_INVALID_PARAMETER => 0,
                e => e,
            };
        }
        let process = OwnedHandle::from_raw_handle(handle);
        let mut times = [FILETIME::default(); 4];
        let [start, end, kernel, user] = &mut times;
        if GetProcessTimes(process.as_raw_handle(), start, end, kernel, user) == 0 {
            return GetLastError();
        }
        if !same_process(*start, expected) {
            return 0;
        }
        match WaitForSingleObject(process.as_raw_handle(), 45_000) {
            WAIT_OBJECT_0 => 0,
            WAIT_TIMEOUT => ERROR_TIMEOUT,
            _ => GetLastError(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_full_creation_ticks_before_waiting() {
        let time = FILETIME {
            dwHighDateTime: 1,
            dwLowDateTime: 7,
        };
        let ticks = 504_911_232_000_000_000 + (1_i64 << 32) + 7;
        assert!(same_process(time, ticks));
        assert!(!same_process(time, ticks - 1));
        assert!(!same_process(time, -1));
    }
}
