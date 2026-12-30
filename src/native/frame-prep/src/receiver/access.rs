//! The host holds authLock while mutating the per-receiver state. Only the
//! result of its private HTTPS check is supplied, never tickets or credentials.
#[derive(Default)]
#[repr(C)]
pub struct AccessLease {
    until: i64,
    next_check: i64,
}

const TTL: i64 = 25_000;
const CHECK_INTERVAL: i64 = 10_000;
const POLL: i32 = 500;

const BIND: i32 = 0;
const REQUEST: i32 = 1;
const RESPONSE: i32 = 2;
const WATCH: i32 = 3;
const END: i32 = 4;
const MATCHING: u32 = 1;
const FORCE_CHECK: u32 = 2;
const MOBILE: u32 = 4;
const PRESENCE: u32 = 8;

const DENY: i32 = 0;
const CURRENT: i32 = 1;
const CHECK: i32 = 2;
const REMOVE: i32 = 3;
const REVOKE: i32 = 4;
const RESET: i32 = 5;
const TERMINATE: i32 = 6;

#[unsafe(no_mangle)]
pub extern "system" fn rd_access_lease(
    lease: &mut AccessLease,
    action: i32,
    now: i64,
    status: i32,
    flags: u32,
) -> i32 {
    let matching = flags & MATCHING != 0;
    match action {
        BIND => {
            lease.until = if matching { now.saturating_add(TTL) } else { 0 };
            DENY
        }
        // Update/restart resumption must be revalidated even on a fresh lease.
        REQUEST if matching && flags & FORCE_CHECK == 0 && now < lease.until => CURRENT,
        REQUEST if matching => CHECK,
        // Removal applies to this receiver, even after the caller was replaced.
        RESPONSE if status == 410 => {
            lease.until = 0;
            REMOVE
        }
        RESPONSE if matching && status == 204 => {
            lease.until = now.saturating_add(TTL);
            CURRENT
        }
        RESPONSE if matching && status == 403 => {
            lease.until = 0;
            REVOKE
        }
        // A failed check neither renews nor extends the previous lease.
        WATCH if matching && now >= lease.next_check => {
            lease.next_check = now.saturating_add(CHECK_INTERVAL);
            -POLL // negative requests a check before the next sleep
        }
        WATCH => POLL,
        END if matching => {
            lease.until = 0;
            if flags & (MOBILE | PRESENCE) == MOBILE {
                RESET
            } else {
                TERMINATE
            }
        }
        _ => DENY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_deadlines_and_failed_or_stale_renewals() {
        let mut lease = AccessLease::default();
        let mut step =
            |event, tick, status, flags| rd_access_lease(&mut lease, event, tick, status, flags);
        assert_eq!(step(REQUEST, 0, 0, MATCHING), CHECK); // restored, no live ticket
        step(BIND, 20, 0, MATCHING);
        assert_eq!(step(WATCH, 20, 0, MATCHING), -500);
        assert_eq!(step(WATCH, 10_019, 0, MATCHING), 500);
        assert_eq!(step(WATCH, 10_020, 0, MATCHING), -500);
        assert_eq!(step(REQUEST, 10_020, 0, MATCHING | FORCE_CHECK), CHECK);
        assert_eq!(step(RESPONSE, 10_021, 204, 0), DENY);
        assert_eq!(step(RESPONSE, 10_022, 503, MATCHING), DENY);
        assert_eq!(step(REQUEST, 25_019, 0, MATCHING), CURRENT);
        assert_eq!(step(REQUEST, 25_020, 0, MATCHING), CHECK);
        assert_eq!(step(RESPONSE, 25_021, 204, MATCHING), CURRENT);
        assert_eq!(step(REQUEST, 25_022, 0, 0), DENY);
        assert_eq!(step(REQUEST, 50_021, 0, MATCHING), CHECK);
    }
    #[test]
    fn removal_is_receiver_wide_but_revocation_requires_the_current_grant() {
        let mut lease = AccessLease::default();
        rd_access_lease(&mut lease, BIND, 1, 0, MATCHING);
        assert_eq!(rd_access_lease(&mut lease, RESPONSE, 2, 403, 0), DENY);
        assert_eq!(
            rd_access_lease(&mut lease, REQUEST, 3, 0, MATCHING),
            CURRENT
        );
        assert_eq!(
            rd_access_lease(&mut lease, RESPONSE, 4, 403, MATCHING),
            REVOKE
        );
        assert_eq!(rd_access_lease(&mut lease, REQUEST, 5, 0, MATCHING), CHECK);
        assert_eq!(
            rd_access_lease(&mut lease, END, 6, 0, MATCHING | MOBILE),
            RESET
        );
        assert_eq!(
            rd_access_lease(&mut lease, END, 7, 0, MATCHING | MOBILE | PRESENCE),
            TERMINATE
        );
        assert_eq!(rd_access_lease(&mut lease, RESPONSE, 8, 410, 0), REMOVE);
    }
}
