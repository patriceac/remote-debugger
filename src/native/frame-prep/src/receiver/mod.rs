//! Logical receiver state across TLS, relay and desktop channels. Timestamps
//! use 100 ns units. Silence is measured on the monotonic clock, never UTC.
mod access;
mod channel;
mod discovery;
mod handoff;
mod operation;

const SECOND: i64 = 10_000_000;
const SILENCE: i64 = 15 * SECOND;
const GRACE: i64 = 600 * SECOND;
const PAIRED: u32 = 1;
const MATCHED: u32 = 2;
const MOBILE: u32 = 4;
const ENDED: u32 = 8;
const LOST: u32 = 16;
const EXPIRED: u32 = 32;

#[repr(C)]
#[derive(Default)]
pub struct Session {
    seen: i64,
    lost: i64,
    lost_utc: i64,
    restart: i64,
    started: i64,
    flags: u32,
    reserved: u32,
}

impl Session {
    fn disconnect(&mut self, now: i64, utc: i64) {
        if self.flags & (PAIRED | LOST | ENDED) == PAIRED {
            self.flags |= LOST;
            self.lost = now;
            self.lost_utc = utc;
        }
    }

    fn expired(&mut self, now: i64, utc: i64) -> bool {
        let missed = self.seen.saturating_add(SILENCE);
        if now >= missed {
            // A late poll must not extend the recovery window.
            self.disconnect(missed, utc.saturating_sub(now.saturating_sub(missed)));
        }
        if self.restart != 0 {
            utc >= self.restart
        } else {
            self.flags & LOST != 0 && now.saturating_sub(self.lost) >= GRACE
        }
    }

    fn connected(&mut self, now: i64) {
        self.flags &= !LOST;
        self.seen = now;
        self.lost = 0;
        self.lost_utc = 0;
    }
}

// A service-owned desktop can disappear while the network owner stays up.
// Only an independent screen-only receiver must end on loss of its desktop.
#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_watch(s: &mut Session, now: i64, utc: i64, facts: u32) -> i32 {
    let transitioning = facts & 1 != 0;
    let standalone_screen = facts & 2 != 0;
    let release_update = facts & 4 != 0;
    if transitioning {
        return 0;
    }
    let expired = s.expired(now, utc);
    let lost = s.flags & (PAIRED | LOST) == PAIRED | LOST;
    if expired || s.flags & ENDED != 0 || (standalone_screen && lost) {
        return if release_update { 2 } else { 3 };
    }
    i32::from(lost)
}

// One state per receiver, serialized by the host alongside snapshot comparison
// and update activity notifications. No tokens or networking handles cross here.
#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_session(
    s: &mut Session,
    action: i32,
    now: i64,
    utc: i64,
    value: i64,
    options: u32,
    deadline: &mut i64,
) -> i32 {
    match action {
        0 => {} // snapshot
        1 => {
            *s = Session {
                seen: now,
                started: if value == 0 { utc } else { value },
                flags: PAIRED | (options & (MATCHED | MOBILE)),
                ..Session::default()
            };
        }
        2 => {
            if s.flags & (PAIRED | ENDED) == PAIRED && !s.expired(now, utc) {
                s.connected(now);
            }
        }
        3 => s.flags = (s.flags & !MATCHED) | (options & MATCHED),
        4 => {
            if s.flags & (PAIRED | ENDED) != PAIRED
                || value <= utc
                || value > utc.saturating_add(3600 * SECOND)
            {
                return -1;
            }
            s.restart = value;
        }
        5 => {
            s.restart = 0;
            s.connected(now);
        }
        6 => s.disconnect(now, utc),
        7 => s.flags = (s.flags & LOST) | ENDED,
        8 => *s = Session::default(),
        _ => return -1,
    }
    if action != 0 {
        return 0;
    }
    let expired = s.expired(now, utc);
    *deadline = if s.restart != 0 {
        s.restart
    } else if s.flags & LOST != 0 {
        s.lost_utc.saturating_add(GRACE)
    } else {
        0
    };
    (s.flags | if expired { EXPIRED } else { 0 }) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_survives_switch_but_does_not_extend_expiry() {
        let mut s = Session {
            flags: PAIRED,
            ..Session::default()
        };
        assert_eq!(rd_receiver_watch(&mut s, SILENCE, SILENCE, 0), 1);
        assert_eq!(rd_receiver_watch(&mut s, SILENCE, SILENCE, 2), 3);
        assert_eq!(rd_receiver_watch(&mut s, SILENCE + GRACE, 0, 1), 0);
        assert_eq!(rd_receiver_watch(&mut s, SILENCE + GRACE, 0, 0), 3);
        assert_eq!(rd_receiver_watch(&mut s, SILENCE + GRACE, 0, 4), 2);
    }
    #[test]
    fn late_heartbeat_does_not_revive_expired_grant() {
        let mut s = Session::default();
        let mut deadline = 0;
        let mut step = |op, t: i64| {
            let flags =
                rd_receiver_session(&mut s, op, t, 100 + t, 0, MATCHED | MOBILE, &mut deadline);
            (flags as u32, deadline)
        };
        let live = PAIRED | MATCHED | MOBILE;
        step(1, 0);
        assert_eq!(step(0, SILENCE - 1), (live, 0));
        assert_eq!(step(0, SILENCE + 1), (live | LOST, 100 + SILENCE + GRACE));
        step(2, SILENCE + GRACE - 1);
        assert_eq!(step(0, SILENCE + GRACE), (live, 0));
        let end = 2 * (SILENCE + GRACE) - 1;
        step(2, end);
        assert_eq!(step(0, end), (live | LOST | EXPIRED, 100 + end));
        step(8, end);
        assert_eq!(step(0, end), (0, 0));
    }
    #[test]
    fn restart_window_and_disconnect_are_distinct() {
        let mut s = Session::default();
        let mut deadline = 0;
        let mut step =
            |op, time, arg| rd_receiver_session(&mut s, op, time, time, arg, 0, &mut deadline);
        assert_eq!(step(4, 1, 100), -1);
        step(1, 1, 0);
        assert_eq!(step(4, 1, 3600 * SECOND + 2), -1);
        assert_eq!(step(4, 1, 1200 * SECOND), 0);
        step(6, 2, 0);
        assert_eq!(step(0, 900 * SECOND, 0), (PAIRED | LOST) as i32);
        step(5, 901 * SECOND, 0);
        assert_eq!(step(0, 901 * SECOND, 0), PAIRED as i32);
        step(7, 902 * SECOND, 0);
        step(2, 903 * SECOND, 0);
        assert_eq!(step(0, 903 * SECOND, 0), ENDED as i32);
    }
}
