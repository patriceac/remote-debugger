//! Logical receiver state across TLS, relay and desktop channels. Timestamps
//! use 100 ns units. Silence is measured on the monotonic clock, never UTC.
mod access;
mod channel;
mod discovery;
mod handoff;
pub(crate) mod host;
mod operation;

const SECOND: i64 = 10_000_000;
const SILENCE: i64 = 15 * SECOND;
const GRACE: i64 = 600 * SECOND;
const PAIRED: u32 = 1;
const MATCHED: u32 = 2;
const MOBILE: u32 = 4;
const ENDED: u32 = 8;
const LOST: u32 = 16;
const CONNECTED: u32 = 32;
const UPDATING: u32 = 64;

// Match every externally observable field, including the phase during an
// update. A heartbeat may have restored a lost session since the UI read it.
#[derive(Default, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Snapshot {
    started: i64,
    deadline: i64,
    flags: u32,
    phase: i32,
}

const PAIRING: i32 = 0;
const LIVE: i32 = 1;
const RECONNECTING: i32 = 2;
const UPDATE: i32 = 3;
const FINISHED: i32 = 4;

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

    fn snapshot(&mut self, now: i64, utc: i64, updating: bool) -> Snapshot {
        let expired = self.expired(now, utc);
        let connected = self.flags & (PAIRED | LOST | ENDED) == PAIRED;
        Snapshot {
            started: self.started,
            deadline: if self.restart != 0 {
                self.restart
            } else if self.flags & LOST != 0 {
                self.lost_utc.saturating_add(GRACE)
            } else {
                0
            },
            flags: self.flags & (PAIRED | MATCHED | MOBILE) | if connected { CONNECTED } else { 0 },
            phase: if expired || self.flags & ENDED != 0 {
                FINISHED
            } else if self.flags & PAIRED == 0 {
                PAIRING
            } else if !connected {
                RECONNECTING
            } else if updating {
                UPDATE
            } else {
                LIVE
            },
        }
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

// One state per receiver, serialized by the host alongside update activity
// notifications. No tokens or networking handles cross here.
#[unsafe(no_mangle)]
pub extern "system" fn rd_receiver_session(
    s: &mut Session,
    action: i32,
    now: i64,
    utc: i64,
    value: i64,
    options: u32,
    view: &mut Snapshot,
) -> i32 {
    match action {
        0 => {
            *view = s.snapshot(now, utc, options & UPDATING != 0);
            return i32::from(view.phase == FINISHED);
        }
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
        7 | 9 => {
            if action == 9
                && (view.flags & PAIRED == 0
                    || *view != s.snapshot(now, utc, options & UPDATING != 0))
            {
                return 0;
            }
            s.flags = (s.flags & LOST) | ENDED;
            return 1;
        }
        8 => *s = Session::default(),
        10 => {
            let current = s.snapshot(now, utc, false);
            let configure = current.flags & PAIRED == 0;
            let active = options & 1 != 0;
            let enabled = options & 2 != 0;
            let stop = active && (!enabled || current.flags & CONNECTED == 0);
            return i32::from(configure) | (i32::from(stop) << 1);
        }
        _ => return -1,
    }
    0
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
        let mut view = Snapshot::default();
        let mut step = |op, t: i64| {
            rd_receiver_session(&mut s, op, t, 100 + t, 0, MATCHED | MOBILE, &mut view);
            (view.flags, view.phase, view.deadline)
        };
        let live = PAIRED | MATCHED | MOBILE;
        step(1, 0);
        assert_eq!(step(0, SILENCE - 1), (live | CONNECTED, LIVE, 0));
        assert_eq!(
            step(0, SILENCE + 1),
            (live, RECONNECTING, 100 + SILENCE + GRACE)
        );
        step(2, SILENCE + GRACE - 1);
        assert_eq!(step(0, SILENCE + GRACE), (live | CONNECTED, LIVE, 0));
        let end = 2 * (SILENCE + GRACE) - 1;
        step(2, end);
        assert_eq!(step(0, end), (live, FINISHED, 100 + end));
        step(8, end);
        assert_eq!(step(0, end), (0, PAIRING, 0));
    }
    #[test]
    fn restart_window_and_disconnect_are_distinct() {
        let mut s = Session::default();
        let mut view = Snapshot::default();
        let mut step = |op, time, arg| {
            let result = rd_receiver_session(&mut s, op, time, time, arg, 0, &mut view);
            (result, view.phase, view.deadline)
        };
        assert_eq!(step(4, 1, 100).0, -1);
        step(1, 1, 0);
        assert_eq!(step(4, 1, 3600 * SECOND + 2).0, -1);
        assert_eq!(step(4, 1, 1200 * SECOND).0, 0);
        step(6, 2, 0);
        assert_eq!(step(0, 900 * SECOND, 0), (0, RECONNECTING, 1200 * SECOND));
        step(5, 901 * SECOND, 0);
        assert_eq!(step(0, 901 * SECOND, 0), (0, LIVE, 0));
        step(7, 902 * SECOND, 0);
        step(2, 903 * SECOND, 0);
        assert_eq!(step(0, 903 * SECOND, 0), (1, FINISHED, 0));
    }

    #[test]
    fn stale_end_cannot_stop_a_restored_or_updating_session() {
        let mut s = Session::default();
        let mut view = Snapshot::default();
        let mut step = |op, t, flags| rd_receiver_session(&mut s, op, t, t, 0, flags, &mut view);
        assert_eq!(step(10, 0, 3), 3); // unpaired, active WAN
        step(1, 1, MOBILE);
        assert_eq!(step(10, 1, 3), 0);
        step(6, 2, 0);
        step(0, 3, 0);
        assert_eq!(step(10, 3, 3), 2);
        step(2, 4, 0);
        assert_eq!(step(9, 5, 0), 0);
        step(0, 6, 0);
        assert_eq!(step(9, 7, UPDATING), 0);
        step(0, 8, UPDATING);
        assert_eq!(step(9, 9, UPDATING), 1);
        assert_eq!(step(0, 10, 0), 1);
        assert_eq!(view.phase, FINISHED);
        assert_eq!(view.flags, 0);
        assert_eq!(view.started, 1);
    }
}
