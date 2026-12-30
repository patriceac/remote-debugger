//! Per-host state. The signed host holds its console lock for a complete
//! observation and retains all handles, SIDs, transport proofs and grants.
const REGISTERED: i32 = 1;
const SIGNED_OUT: i32 = 2;
const PRESENCE: i32 = 3;
const LOCKED: i32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Lease {
    deadline: i64,
    retry_at: i64,
    session: i32,
    pending: i32,
    replaced: i32,
    closing: i32,
}

impl Lease {
    fn current(&self, session: i32, now: i64) -> bool {
        session > 0 && self.session == session && now < self.deadline
    }
}

#[repr(C)]
#[derive(Default)]
pub struct Observation {
    now: i64,
    previous_mode: i32,
    previous_session: i32,
    mode: i32,
    session: i32,
    logged_off: i32,
    same_user: i32,
    watch: i32, // -1 = poll, 0 = viewer stopped, 1 = authenticated renewal
    sharing: i32,
    helper: i32,
    helper_matches: i32,
    prepared_matches: i32,
    prepared_generation: i32,
    user_present: i32,
}

// Match NativeConsole.Change. Expiry is applied before renewal, even on a
// single poll. A renewed lease may never resurrect an expired helper.
const CANCEL_PREPARATION: i32 = 1;
const RETIRE: i32 = 2;
const CHANGE: i32 = 4;
const KEEP_REGISTERED: i32 = 8;
const REUSE: i32 = 16;
const SIGN_IN: i32 = 32;
const PREPARE: i32 = 64;

#[unsafe(no_mangle)]
pub extern "system" fn rd_console_observe(lease: &mut Lease, o: &Observation) -> i32 {
    let mut actions = 0;
    let expired = lease.session != 0 && !lease.current(o.session, o.now);
    if expired {
        *lease = Lease::default();
        if !matches!(o.previous_mode, SIGNED_OUT | LOCKED) {
            actions |= RETIRE;
        }
    }
    let helper = o.helper != 0 && actions & RETIRE == 0;
    if o.sharing != 1
        || o.session <= 0
        || !matches!(o.mode, REGISTERED..=LOCKED)
        || !matches!(o.watch, -1 | 1)
    {
        *lease = Lease::default();
    } else if o.watch == 1 {
        if lease.session == 0 {
            lease.pending = i32::from(!helper && matches!(o.mode, REGISTERED | PRESENCE));
        }
        lease.session = o.session;
        lease.deadline = o.now.saturating_add(5000);
    }

    let same_login = o.same_user == 1
        && o.previous_session == o.session
        && !(o.logged_off > 0 && o.logged_off == o.session);
    if !same_login || o.mode != o.previous_mode {
        actions |= CHANGE;
        if same_login && matches!(o.mode, REGISTERED | LOCKED) {
            actions |= KEEP_REGISTERED;
        }
    }
    if matches!(o.mode, SIGNED_OUT | LOCKED) {
        actions |= SIGN_IN;
    }
    if lease.session != 0 && helper && o.helper_matches == 1 {
        actions |= REUSE;
    }
    if expired
        || o.logged_off > 0
        || lease.session == 0
        || o.prepared_matches == 0
        || !matches!(o.mode, LOCKED | PRESENCE)
    {
        actions |= CANCEL_PREPARATION;
    }
    if lease.session != 0
        && o.mode == LOCKED
        && o.user_present == 1
        && o.logged_off == 0
        && (actions & (CHANGE | CANCEL_PREPARATION) != 0 || o.prepared_generation == 0)
    {
        actions |= PREPARE;
    }
    actions
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_console_exited(lease: &mut Lease, now: i64, code: i32) {
    if lease.session == 0 {
        return;
    }
    // WTS can still report the outgoing user during DBG_TERMINATE_PROCESS.
    if code == 0x40010004 {
        lease.closing = 1;
    } else if lease.replaced == 0 && lease.closing == 0 {
        lease.retry_at = now.saturating_add(100);
        lease.pending = 1;
        lease.replaced = 1;
    }
}

// No launch takes place here. The host revalidates the live desktop and
// the local permission immediately before consuming a warmup attempt.
#[unsafe(no_mangle)]
pub extern "system" fn rd_console_helper(
    lease: &Lease,
    mode: i32,
    session: i32,
    running: i32,
    now: i64,
    signed_out_at: i64,
) -> i32 {
    if running != 0 || session <= 0 {
        return 0;
    }
    match mode {
        SIGNED_OUT
            if lease.closing != 0
                && signed_out_at > 0
                && (0..1000).contains(&now.saturating_sub(signed_out_at)) =>
        {
            0
        }
        SIGNED_OUT | LOCKED => 1,
        PRESENCE | REGISTERED
            if lease.pending == 1 && lease.current(session, now) && now >= lease.retry_at =>
        {
            2
        }
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_console_connection(
    mode: i32,
    session: i32,
    owner: i32,
    alive: i32,
) -> i32 {
    if owner == 0 || matches!(mode, LOCKED | PRESENCE) {
        1
    } else if owner == session && alive == 1 {
        0
    } else {
        2 // Defer to an existing, boot-bound restart receiver.
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_console_current(
    caller: i32,
    session: i32,
    logged_off: i32,
    verified: i32,
    relay: i32,
) -> i32 {
    if verified != 1 || caller <= 0 || caller != session || logged_off == caller {
        return 0;
    }
    if relay == 1 { 2 } else { 1 }
}

// Only prior, authenticated Windows observations are considered. A stale
// change and a missing change both arrive as change_session = 0.
const OWNER: i32 = 1;
const HELPER: i32 = 2;
const LOCK_ONLY: i32 = 4;
const TRANSITION: i32 = 8;
const CHANGE_NOTICE: i32 = 16;
const VIDEO: i32 = 32;

#[unsafe(no_mangle)]
pub extern "system" fn rd_console_attach(
    lease: &Lease,
    now: i64,
    mode: i32,
    session: i32,
    caller: i32,
    transport: i32,
    change_session: i32,
    signed_out: i32,
) -> i32 {
    let video = lease.current(session, now) && transport == 1;
    let mut result = if caller == 0 {
        OWNER
    } else if caller <= 0
        || caller != session
        || transport != 1
        || !(matches!(mode, SIGNED_OUT | LOCKED) || video)
    {
        return 0;
    } else if mode == SIGNED_OUT {
        HELPER
    } else {
        HELPER | LOCK_ONLY
    };
    if video {
        result |= VIDEO;
    }
    if change_session > 0 && session > 0 {
        let logoff = signed_out == 1 && mode == SIGNED_OUT;
        if video && (change_session == session || logoff) {
            result |= TRANSITION;
        }
        if caller == 0
            && (logoff || (signed_out == 0 && mode == PRESENCE && change_session == session))
        {
            result |= CHANGE_NOTICE;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_rechecks_session_and_separates_sign_in_from_user_desktops() {
        let lease = Lease {
            session: 3,
            deadline: 1500,
            ..Default::default()
        };
        assert_eq!(rd_console_current(3, 3, 0, 1, 1), 2);
        assert_eq!(rd_console_current(3, 3, 3, 1, 1), 0);
        assert_eq!(rd_console_current(3, 3, 0, 0, 1), 0);
        assert_eq!(rd_console_attach(&lease, 1000, LOCKED, 3, 4, 1, 0, 0), 0);
        assert_eq!(rd_console_attach(&lease, 1000, LOCKED, 3, 3, 0, 0, 0), 0);
        assert_eq!(
            rd_console_attach(&lease, 1499, PRESENCE, 3, 3, 1, 3, 0),
            HELPER | LOCK_ONLY | VIDEO | TRANSITION
        );
        assert_eq!(rd_console_attach(&lease, 1500, PRESENCE, 3, 3, 1, 3, 0), 0);
        assert_eq!(
            rd_console_attach(&lease, 1500, LOCKED, 3, 3, 1, 3, 0),
            HELPER | LOCK_ONLY
        );
        assert_eq!(
            rd_console_attach(&lease, 1000, SIGNED_OUT, 3, 0, 1, 2, 1),
            OWNER | VIDEO | TRANSITION | CHANGE_NOTICE
        );
        assert_eq!(
            rd_console_attach(&lease, 1000, PRESENCE, 3, 0, 1, 2, 0),
            OWNER | VIDEO
        );
    }

    #[test]
    fn locked_listener_is_parked_only_for_the_same_login() {
        let mut lease = Lease::default();
        let mut o = Observation {
            previous_mode: REGISTERED,
            previous_session: 3,
            mode: LOCKED,
            session: 3,
            same_user: 1,
            watch: 1,
            sharing: 1,
            user_present: 1,
            ..Default::default()
        };
        let actions = rd_console_observe(&mut lease, &o);
        assert_eq!(
            actions & (CHANGE | KEEP_REGISTERED | PREPARE),
            CHANGE | KEEP_REGISTERED | PREPARE
        );
        o.logged_off = 3;
        assert_eq!(
            rd_console_observe(&mut lease, &o) & (KEEP_REGISTERED | PREPARE),
            0
        );
        o.logged_off = 0;
        o.same_user = 0;
        assert_eq!(rd_console_observe(&mut lease, &o) & KEEP_REGISTERED, 0);
    }

    #[test]
    fn poll_cannot_renew_or_transfer_a_lease() {
        let mut l = Lease::default();
        let mut o = Observation {
            previous_mode: PRESENCE,
            mode: PRESENCE,
            session: 2,
            watch: 1,
            sharing: 1,
            helper: 1,
            helper_matches: 1,
            ..Default::default()
        };
        assert_ne!(rd_console_observe(&mut l, &o) & REUSE, 0);
        o.watch = -1;
        o.now = 4999;
        rd_console_observe(&mut l, &o);
        assert_eq!(l.deadline, 5000);
        o.now = 5000;
        assert_eq!(rd_console_observe(&mut l, &o) & (REUSE | RETIRE), RETIRE);
        assert_eq!(l.session, 0);
        o.watch = 1;
        rd_console_observe(&mut l, &o);
        o.session = 4;
        o.watch = -1;
        rd_console_observe(&mut l, &o);
        assert_eq!(l.session, 0);
        o.watch = 1;
        o.sharing = 0;
        rd_console_observe(&mut l, &o);
        assert_eq!(l.session, 0);
    }

    #[test]
    fn single_retry_then_retire_outgoing_session() {
        let mut l = Lease {
            session: 3,
            deadline: 5000,
            ..Default::default()
        };
        rd_console_exited(&mut l, 1000, 1);
        assert_eq!(rd_console_helper(&l, PRESENCE, 3, 0, 1099, 0), 0);
        assert_eq!(rd_console_helper(&l, REGISTERED, 3, 0, 1100, 0), 2);
        l.pending = 0;
        rd_console_exited(&mut l, 1200, 1);
        assert_eq!(rd_console_helper(&l, PRESENCE, 3, 0, 1400, 0), 0);
        rd_console_exited(&mut l, 1400, 0x40010004);
        assert_eq!(rd_console_helper(&l, SIGNED_OUT, 3, 0, 1450, 1400), 0);
        assert_eq!(rd_console_helper(&l, SIGNED_OUT, 3, 0, 2400, 1400), 1);
        assert_eq!(rd_console_helper(&l, LOCKED, 3, 1, 1500, 0), 0);
    }
}
