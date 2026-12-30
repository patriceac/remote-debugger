//! Console supervision for the installed broker. The host samples WTS and owns
//! process handles. All mutable transitions run under its worker replacement lock.
use windows_sys::Win32::{
    Foundation::{GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{WaitForMultipleObjects, WaitForSingleObject},
};

/// # Safety
/// The host pins both handles and the nonthrowing callback until this returns.
/// A pending session notification wakes one scan, with a one-second fallback
/// for a missed WTS event. Cancellation wins over simultaneous notifications.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_supervisor_watch(
    stop: HANDLE,
    changed: HANDLE,
    scan: extern "system" fn() -> i32,
) -> u32 {
    let handles = [stop, changed];
    loop {
        match unsafe { WaitForSingleObject(stop, 0) } {
            WAIT_OBJECT_0 => return 0,
            WAIT_TIMEOUT => {}
            _ => return unsafe { GetLastError() },
        }
        if scan() == 0 {
            return 0;
        }
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 1000) } {
            WAIT_OBJECT_0 => return 0,
            WAIT_TIMEOUT => {}
            n if n == WAIT_OBJECT_0 + 1 => {}
            _ => return unsafe { GetLastError() },
        }
    }
}

const DISABLED: i32 = 0;
const REGISTERED: i32 = 1;
const SIGNED_OUT: i32 = 2;
const PRESENCE: i32 = 3;
const LOCK_SCREEN: i32 = 4;

#[unsafe(no_mangle)]
pub extern "system" fn rd_supervisor_mode(session: i32, facts: u32) -> i32 {
    const ENABLED: u32 = 1;
    const HAS_TOKEN: u32 = 2;
    const NAMED: u32 = 4;
    const OWNER: u32 = 8;
    const PRIVATE: u32 = 16;
    const LOCKED: u32 = 32;
    if session <= 0 || facts & ENABLED == 0 {
        return DISABLED;
    }
    if facts & HAS_TOKEN == 0 {
        return SIGNED_OUT;
    }
    let private = facts & (NAMED | PRIVATE) == NAMED | PRIVATE;
    if private && facts & LOCKED != 0 {
        LOCK_SCREEN
    } else if facts & OWNER != 0 {
        REGISTERED
    } else if private {
        PRESENCE
    } else {
        DISABLED
    }
}

// WTS logon/logoff publish a new transition. Lock/unlock clear one. Unrelated
// notifications still wake the worker but must not invalidate the active login.
#[unsafe(no_mangle)]
pub extern "system" fn rd_supervisor_event(
    reason: i32,
    session: i32,
    active: i32,
    mode: i32,
) -> i32 {
    match reason {
        _ if session <= 0 => 0,
        5 => 2,
        6 if session == active && matches!(mode, REGISTERED | PRESENCE | LOCK_SCREEN) => 4,
        6 => 3,
        7 | 8 => 5,
        _ => 1,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_supervisor_worker(mode: i32, facts: u32) -> u32 {
    const DIRECT: u32 = 1;
    const SERVICE: u32 = 2;
    const WORKER: u32 = 4;
    const CURRENT: u32 = 8;
    const STARTED: u32 = 16;
    const STALE_PIPE: u32 = 32;
    const CLEAR_DIRECT: u32 = 1;
    const ENSURE_SERVICE: u32 = 2;
    const STOP: u32 = 4;
    const LAUNCH: u32 = 8;
    let mut actions = if mode == REGISTERED && facts & DIRECT != 0 {
        0
    } else {
        CLEAR_DIRECT
    };
    if facts & SERVICE != 0 {
        return if actions == 0 {
            0
        } else {
            actions | ENSURE_SERVICE
        };
    }
    let exists = facts & WORKER != 0;
    let stale = facts & CURRENT == 0
        || facts & STALE_PIPE != 0
        || !matches!(mode, SIGNED_OUT | REGISTERED)
        || mode == SIGNED_OUT && facts & STARTED != 0;
    if exists && stale {
        actions |= STOP;
    }
    if mode == SIGNED_OUT && (!exists || stale) {
        actions |= LAUNCH;
    }
    actions
}

// Preserve a user's explicit Quit for this login. A new login can reset it,
// but an existing disabled or revoked owner profile must remain disabled.
#[unsafe(no_mangle)]
pub extern "system" fn rd_supervisor_desktop(mode: i32, facts: u32) -> u32 {
    const CHANGED: u32 = 1;
    const ENROLLED: u32 = 2;
    const OWNER_PROFILE: u32 = 4;
    const STARTED: u32 = 8;
    const BUSY: u32 = 16;
    const NAMED: u32 = 32;
    const RESET: u32 = 1;
    const START: u32 = 2;
    let enrolled = facts & ENROLLED != 0;
    let reset = facts & CHANGED != 0 && (enrolled || mode == REGISTERED);
    let needed = mode == REGISTERED || mode == DISABLED && enrolled && facts & OWNER_PROFILE == 0;
    let mut actions = if reset { RESET } else { 0 };
    if needed && (reset || facts & STARTED == 0) && facts & (BUSY | NAMED) == BUSY | NAMED {
        actions |= START;
    }
    actions
}

// A restart claim consumes a one-shot journal entry. Do not query it until the
// service is idle and there is no dedicated signed-out worker to hand over.
#[unsafe(no_mangle)]
pub extern "system" fn rd_supervisor_claim(facts: u32) -> u32 {
    const STANDBY: u32 = 1;
    const ENABLED: u32 = 2;
    const BUSY: u32 = 4;
    const SERVICE: u32 = 8;
    const RUNNING: u32 = 16;
    const SAME_SESSION: u32 = 32;
    const LIVE_HANDOFF: u32 = 64;
    const RESTART: u32 = 128;
    const CHECK_JOURNAL: u32 = 1;
    const REUSE: u32 = 2;
    let mut actions = 0;
    if facts & (STANDBY | ENABLED | BUSY) == (STANDBY | ENABLED)
        && (facts & SERVICE != 0 || facts & RUNNING == 0)
    {
        actions |= CHECK_JOURNAL;
    }
    if facts & (RUNNING | SAME_SESSION) == (RUNNING | SAME_SESSION)
        && facts & (LIVE_HANDOFF | RESTART) != 0
    {
        actions |= REUSE;
    }
    actions
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_supervisor_release(mode: i32, facts: u32) -> i32 {
    const SERVICE: u32 = 1;
    const OWNER: u32 = 2;
    const CURRENT: u32 = 4;
    const PREVIOUS: u32 = 8;
    const END: u32 = 16;
    const HANDOFF: u32 = 32;
    const HANDOFF_OWNER: u32 = 64;
    match () {
        _ if facts & SERVICE == 0 && facts & HANDOFF == 0 => 0,
        _ if facts & SERVICE == 0 && facts & HANDOFF_OWNER == 0 => -2,
        _ if facts & SERVICE == 0 => 5, // release dedicated worker and handoff
        _ if facts & OWNER == 0 => -1,
        _ if facts & CURRENT == 0 && facts & (PREVIOUS | END) == (PREVIOUS | END) => 4,
        _ if facts & CURRENT == 0 => 0,
        _ if facts & END != 0 => 3,
        _ if mode == REGISTERED => 2,
        _ => 1,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_supervisor_attach(
    mode: i32,
    session: i32,
    caller: i32,
    facts: u32,
) -> u32 {
    const STOPPING: u32 = 1;
    const PUBLISHING: u32 = 2;
    const READY: u32 = 4;
    const SIGN_IN: u32 = 1;
    const DESKTOP: u32 = 2;
    const DRAIN: u32 = 4;
    const RESTORE: u32 = 8;
    if session <= 0 || session != caller || facts & STOPPING != 0 {
        return 0;
    }
    let mut actions = match mode {
        SIGNED_OUT => SIGN_IN,
        REGISTERED => DESKTOP,
        _ => return 0,
    };
    if facts & READY != 0 {
        actions |= DRAIN;
    }
    if facts & PUBLISHING == 0 {
        actions |= RESTORE;
    }
    actions
}

#[repr(C)]
#[derive(Default)]
pub struct Standby {
    active_until: i64,
    last_delivery: i64,
    parking: i32,
    reserved: i32,
}

/// # Safety
/// The service lends an exclusive, initialized state for this call only.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_supervisor_standby(
    state: *mut Standby,
    event: i32,
    now: i64,
    pending: i32,
    enabled: i32,
) -> i32 {
    let Some(s) = (unsafe { state.as_mut() }) else {
        return 0;
    };
    match event {
        0 => {
            *s = Standby {
                active_until: now.saturating_add(10_000),
                ..Standby::default()
            }
        }
        1 => s.active_until = now.saturating_add(30_000),
        2 => s.last_delivery = now,
        3 => {
            if now < s.active_until
                || !(-1..=0).contains(&pending)
                || enabled != 0
                    && (pending < 0 || !(0..5_000).contains(&now.saturating_sub(s.last_delivery)))
            {
                return 0;
            }
            s.parking = 1;
        }
        4 => return i32::from(s.parking == 0 && (-1..12).contains(&pending) && enabled == 1),
        _ => return 0,
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_change_wakes_scan_and_cancellation_wins() {
        use std::{
            os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
            ptr,
            sync::atomic::{AtomicUsize, Ordering},
        };
        use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
        static SCANS: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn scan() -> i32 {
            i32::from(SCANS.fetch_add(1, Ordering::SeqCst) == 0)
        }
        let event = |set| {
            let raw = unsafe { CreateEventW(ptr::null(), 0, set, ptr::null()) };
            assert!(!raw.is_null());
            unsafe { OwnedHandle::from_raw_handle(raw) }
        };
        let stop = event(0);
        let changed = event(1);
        let run =
            || unsafe { rd_supervisor_watch(stop.as_raw_handle(), changed.as_raw_handle(), scan) };
        assert_eq!(run(), 0);
        assert_eq!(SCANS.load(Ordering::SeqCst), 2);
        unsafe {
            SetEvent(stop.as_raw_handle());
            SetEvent(changed.as_raw_handle());
        }
        assert_eq!(run(), 0);
        assert_eq!(SCANS.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn account_and_lock_are_independent() {
        for facts in 0..64 {
            assert_eq!(rd_supervisor_mode(0, facts), DISABLED);
        }
        assert_eq!(rd_supervisor_mode(3, 1), SIGNED_OUT);
        assert_eq!(rd_supervisor_mode(3, 7), DISABLED);
        assert_eq!(rd_supervisor_mode(3, 23), PRESENCE);
        assert_eq!(rd_supervisor_mode(3, 31), REGISTERED);
        assert_eq!(rd_supervisor_mode(3, 63), LOCK_SCREEN);
        assert_eq!(rd_supervisor_mode(3, 55), LOCK_SCREEN);
        assert_eq!(rd_supervisor_event(6, 4, 3, REGISTERED), 3);
        assert_eq!(rd_supervisor_event(6, 3, 3, REGISTERED), 4);
        assert_eq!(rd_supervisor_event(7, 3, 3, REGISTERED), 5);
    }

    #[test]
    fn replace_only_stale_workers_and_respect_quit() {
        assert_eq!(rd_supervisor_worker(REGISTERED, 3), 0);
        assert_eq!(rd_supervisor_worker(SIGNED_OUT, 12), 1);
        assert_eq!(rd_supervisor_worker(SIGNED_OUT, 28), 1 | 4 | 8);
        assert_eq!(rd_supervisor_worker(LOCK_SCREEN, 3), 1 | 2);
        assert_eq!(rd_supervisor_desktop(REGISTERED, 56), 0);
        assert_eq!(rd_supervisor_desktop(REGISTERED, 57), 3);
        assert_eq!(rd_supervisor_desktop(DISABLED, 63), 1);
        assert_eq!(rd_supervisor_desktop(PRESENCE, 59), 1);
    }

    #[test]
    fn handoffs_require_the_current_worker_and_expire_with_the_login() {
        assert_eq!(rd_supervisor_claim(3), 1);
        assert_eq!(rd_supervisor_claim(7), 0);
        assert_eq!(rd_supervisor_claim(19), 0);
        assert_eq!(rd_supervisor_claim(16 | 32 | 64), 2);
        assert_eq!(rd_supervisor_claim(16 | 128), 0);
        assert_eq!(rd_supervisor_release(REGISTERED, 1 | 4 | 16), -1);
        assert_eq!(rd_supervisor_release(REGISTERED, 1 | 2 | 4), 2);
        assert_eq!(rd_supervisor_release(LOCK_SCREEN, 1 | 2 | 4), 1);
        assert_eq!(rd_supervisor_release(REGISTERED, 1 | 2 | 8 | 16), 4);
        assert_eq!(rd_supervisor_release(REGISTERED, 32), -2);
        assert_eq!(rd_supervisor_release(REGISTERED, 32 | 64), 5);
        assert_eq!(rd_supervisor_attach(REGISTERED, 7, 7, 4), 2 | 4 | 8);
        assert_eq!(rd_supervisor_attach(SIGNED_OUT, 7, 7, 2), 1);
        assert_eq!(rd_supervisor_attach(REGISTERED, 7, 8, 4), 0);
        assert_eq!(rd_supervisor_attach(REGISTERED, 7, 7, 1), 0);
        assert_eq!(rd_supervisor_attach(LOCK_SCREEN, 7, 7, 4), 0);
    }

    #[test]
    fn park_only_with_a_fresh_idle_receiver_and_close_admission_atomically() {
        let mut state = Standby::default();
        let mut step = |event, tick, pending| unsafe {
            rd_supervisor_standby(&mut state, event, tick, pending, 1)
        };
        step(0, 0, -1);
        step(2, 9000, 0);
        assert_eq!(step(3, 9999, 0), 0);
        step(1, 10000, 1);
        assert_eq!(step(3, 40000, 0), 0);
        step(2, 40001, 1);
        assert_eq!(step(3, 40002, 1), 0);
        assert_eq!(step(4, 40002, 0), 1);
        assert_eq!(step(3, 40002, 0), 1);
        assert_eq!(step(4, 40003, 0), 0);
    }
}
