//! Personal approval is bound to an uninterrupted Windows session and controller.
//! The caller holds the same monitor for this state and the live desktop record.
#[repr(C)]
pub(super) struct ShareState {
    generation: i64,
    session: i32,
    sid: [u16; 256],
    controller: [u16; 64],
}

const EMPTY: ShareState = ShareState {
    generation: 0,
    session: 0,
    sid: [0; 256],
    controller: [0; 64],
};
const RESET: i32 = 0;
const CHECK: i32 = 1;
const REMEMBER: i32 = 2;
const MACHINE: i32 = 3;

// Unlike an approval, preparation only reserves a process and its pipe.
// The host compares raw Windows SIDs and retains ownership of both handles.
const PREPARE: i32 = 0;
const BEFORE_LAUNCH: i32 = 1;
const TAKE: i32 = 2;

#[repr(i32)]
#[derive(Debug, PartialEq)]
pub(super) enum PendingAction {
    Discard,
    Keep,
    Start,
    Reuse,
}

#[unsafe(no_mangle)]
pub(super) extern "system" fn rd_share_pending(
    event: i32,
    session: i32,
    sid_len: i32,
    observed_session: i32,
    same_user: i32,
    cancelled: i32,
    locked: i32,
    enabled: i32,
) -> PendingAction {
    use PendingAction::*;
    if session <= 0 || sid_len <= 0 || cancelled != 0 {
        return Discard;
    }
    let matches = session == observed_session && same_user == 1;
    match event {
        PREPARE if matches => Keep,
        PREPARE => Start,
        BEFORE_LAUNCH if matches && locked == 1 => Start,
        TAKE if matches && enabled == 1 => Reuse,
        _ => Discard,
    }
}

/// # Safety
/// The service pins the state exclusively and supplies readable UTF-16 fields
/// for the call. No borrowed pointers or machine-wide grants are retained.
#[unsafe(no_mangle)]
pub(super) unsafe extern "system" fn rd_share_state(
    state: &mut ShareState,
    action: i32,
    expected: i64,
    session: i32,
    sid: *const u16,
    sid_len: i32,
    controller: *const u16,
    controller_len: i32,
) -> i32 {
    if action == RESET {
        *state = ShareState {
            generation: state.generation.saturating_add(1),
            ..EMPTY
        };
        return 1;
    }
    if state.generation != expected
        || expected == i64::MAX
        || session <= 0
        || sid.is_null()
        || controller.is_null()
        || !(1..=256).contains(&sid_len)
        || !(1..=64).contains(&controller_len)
    {
        return 0;
    }
    let sid = unsafe { std::slice::from_raw_parts(sid, sid_len as usize) };
    let controller = unsafe { std::slice::from_raw_parts(controller, controller_len as usize) };
    if sid.contains(&0) || controller.contains(&0) {
        return 0;
    }
    let mut key = ShareState {
        generation: expected,
        session,
        ..EMPTY
    };
    key.sid[..sid.len()].copy_from_slice(sid);
    key.controller[..controller.len()].copy_from_slice(controller);
    match action {
        CHECK => {
            return i32::from(
                state.session == session
                    && state.sid == key.sid
                    && state.controller == key.controller,
            );
        }
        REMEMBER => *state = key,
        // A PC-wide choice must never become a personal grant after revocation.
        MACHINE => {
            *state = ShareState {
                generation: expected,
                ..EMPTY
            }
        }
        _ => return 0,
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_process_follows_the_locked_user_and_requires_sharing_to_reuse() {
        use PendingAction::*;
        assert_eq!(rd_share_pending(PREPARE, 0, 0, 2, 0, 0, 0, 0), Discard);
        assert_eq!(rd_share_pending(PREPARE, 2, 4, 2, 1, 0, 0, 0), Keep);
        assert_eq!(rd_share_pending(PREPARE, 2, 4, 2, 0, 0, 0, 0), Start);
        assert_eq!(rd_share_pending(BEFORE_LAUNCH, 2, 4, 2, 1, 0, 1, 0), Start);
        assert_eq!(
            rd_share_pending(BEFORE_LAUNCH, 2, 4, 2, 1, 0, 0, 0),
            Discard
        );
        assert_eq!(rd_share_pending(TAKE, 2, 4, 2, 1, 0, 0, 1), Reuse);
        assert_eq!(rd_share_pending(TAKE, 2, 4, 3, 1, 0, 0, 1), Discard);
        assert_eq!(rd_share_pending(TAKE, 2, 4, 2, 0, 0, 0, 1), Discard);
        assert_eq!(rd_share_pending(TAKE, 2, 4, 2, 1, 1, 0, 1), Discard);
        assert_eq!(rd_share_pending(TAKE, 2, 4, 2, 1, 0, 0, 0), Discard);
    }

    #[test]
    fn approval_expires_on_switch_and_machine_grants_are_never_cached() {
        let mut state = EMPTY;
        let mut run = |op, generation, session, sid: &str, peer: &str| {
            let sid: Vec<_> = sid.encode_utf16().collect();
            let peer: Vec<_> = peer.encode_utf16().collect();
            unsafe {
                rd_share_state(
                    &mut state,
                    op,
                    generation,
                    session,
                    sid.as_ptr(),
                    sid.len() as i32,
                    peer.as_ptr(),
                    peer.len() as i32,
                )
            }
        };
        assert_eq!(run(CHECK, 0, 2, "user", "peer"), 0);
        assert_eq!(run(REMEMBER, 0, 2, "user", "peer"), 1);
        assert_eq!(run(CHECK, 0, 2, "user", "peer"), 1);
        assert_eq!(run(CHECK, 0, 3, "user", "peer"), 0);
        assert_eq!(run(CHECK, 0, 2, "User", "peer"), 0);
        assert_eq!(run(CHECK, 0, 2, "user", "other"), 0);
        assert_eq!(run(RESET, 0, 0, "", ""), 1);
        assert_eq!(run(REMEMBER, 0, 2, "user", "peer"), 0);
        assert_eq!(run(CHECK, 1, 2, "user", "peer"), 0);
        assert_eq!(run(REMEMBER, 1, 2, "user", "peer"), 1);
        assert_eq!(run(MACHINE, 1, 2, "user", "peer"), 1);
        assert_eq!(run(CHECK, 1, 2, "user", "peer"), 0);
    }
}
