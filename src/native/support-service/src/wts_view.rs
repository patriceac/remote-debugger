//! Read-only console state shared by the client and the service.
use std::ptr::null_mut;
use windows_sys::Win32::System::RemoteDesktop::*;

pub fn rd_console_active() -> u32 {
    unsafe { WTSGetActiveConsoleSessionId() }
}

fn lock_state(id: u32, info: &WTSINFOEXW) -> i32 {
    if info.Level != 1 {
        return -1;
    }
    let data = unsafe { &info.Data.WTSInfoExLevel1 };
    if data.SessionId != id || data.SessionState != WTSActive {
        return -1;
    }
    match data.SessionFlags {
        0 => 1,
        1 => 0,
        _ => -1,
    }
}

pub fn rd_console_locked(id: i32) -> i32 {
    if id <= 0 {
        return -1;
    }
    unsafe {
        let (mut buffer, mut bytes) = (null_mut(), 0);
        if WTSQuerySessionInformationW(
            null_mut(),
            id as u32,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        ) == 0
            || buffer.is_null()
        {
            return -1;
        }
        let state = if bytes as usize >= size_of::<WTSINFOEXW>() {
            lock_state(id as u32, &*buffer.cast())
        } else {
            -1
        };
        WTSFreeMemory(buffer.cast());
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_active_session_reports_unlocked() {
        let mut info = WTSINFOEXW {
            Level: 1,
            ..Default::default()
        };
        info.Data.WTSInfoExLevel1.SessionId = 3;
        info.Data.WTSInfoExLevel1.SessionFlags = 1;
        assert_eq!(lock_state(3, &info), 0);
        assert_eq!(lock_state(4, &info), -1);
        info.Data.WTSInfoExLevel1.SessionFlags = 0;
        assert_eq!(lock_state(3, &info), 1);
        info.Data.WTSInfoExLevel1.SessionState = WTSDisconnected;
        assert_eq!(lock_state(3, &info), -1);
    }
}
