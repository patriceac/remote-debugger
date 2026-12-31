//! An authenticated receiver has one grant. Session deadlines use monotonic
//! 100 ns ticks. Only the displayed start time uses the wall clock.
mod access;
pub(crate) mod active;
pub(crate) mod attended;
pub(crate) mod host;
mod operation;
pub(crate) mod private;

const SECOND: i64 = 10_000_000;
const SILENCE: i64 = 15 * SECOND;
const GRACE: i64 = 600 * SECOND;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Pairing,
    Connected,
    Reconnecting,
    Expired,
}

#[derive(Default)]
struct Session {
    started: i64,
    matched: bool,
    seen: i64,
    lost: Option<i64>,
}

impl Session {
    fn new(started: i64, now: i64, matched: bool) -> Self {
        Self {
            started,
            matched,
            seen: now,
            lost: None,
        }
    }

    fn disconnect(&mut self, now: i64) {
        self.lost.get_or_insert(now);
    }

    fn phase(&mut self, now: i64) -> Phase {
        if self.started == 0 {
            return Phase::Pairing;
        }
        // A late poll must not extend reconnect grace.
        let missed = self.seen.saturating_add(SILENCE);
        if now >= missed {
            self.disconnect(missed);
        }
        match self.lost {
            None => Phase::Connected,
            Some(tick) if now.saturating_sub(tick) < GRACE => Phase::Reconnecting,
            Some(_) => Phase::Expired,
        }
    }

    // Only a newly authenticated packet may end a period of silence.
    fn touch(&mut self, now: i64) -> bool {
        if !matches!(self.phase(now), Phase::Connected | Phase::Reconnecting) {
            return false;
        }
        self.seen = now;
        self.lost = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_current_grant_can_reconnect() {
        assert!(!Session::default().touch(1));
        let mut session = Session::new(1, 0, true);
        assert_eq!(session.phase(SILENCE - 1), Phase::Connected);
        assert_eq!(session.phase(SILENCE + 1), Phase::Reconnecting);
        let last = SILENCE + GRACE - 1;
        assert!(session.touch(last));
        assert_eq!(session.phase(last + 1), Phase::Connected);
        assert!(!session.touch(last + SILENCE + GRACE));
        assert_eq!(session.phase(last + SILENCE + GRACE), Phase::Expired);
    }

    #[test]
    fn repeated_disconnect_cannot_extend_grace() {
        let mut session = Session::new(1, 0, false);
        session.disconnect(1);
        session.disconnect(100);
        assert_eq!(session.phase(GRACE + 1), Phase::Expired);
    }
}
