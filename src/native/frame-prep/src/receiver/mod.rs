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
const LOCAL_PROMPT: i64 = 90 * SECOND;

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
    interrupted: Option<i64>,
}

impl Session {
    fn new(started: i64, now: i64, matched: bool) -> Self {
        Self {
            started,
            matched,
            seen: now,
            lost: None,
            interrupted: None,
        }
    }

    fn disconnect(&mut self, now: i64) {
        self.lost.get_or_insert(now);
    }

    fn interrupt(&mut self, now: i64) -> bool {
        if self.interrupted.is_some()
            || !matches!(self.phase(now), Phase::Connected | Phase::Reconnecting)
        {
            return false;
        }
        self.disconnect(now);
        self.interrupted = Some(now);
        true
    }

    fn phase(&mut self, now: i64) -> Phase {
        if self.started == 0 {
            return Phase::Pairing;
        }
        if self
            .interrupted
            .is_some_and(|at| now.saturating_sub(at) >= LOCAL_PROMPT)
        {
            return Phase::Expired;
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
        self.interrupted = None;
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
    fn local_prompt_limits_recovery_without_extending_a_lost_grant() {
        let mut session = Session::new(1, 0, true);
        assert!(session.interrupt(1));
        assert!(!session.interrupt(2));
        assert_eq!(session.phase(2), Phase::Reconnecting);
        assert!(session.touch(LOCAL_PROMPT));
        assert!(session.interrupt(LOCAL_PROMPT + 1));
        assert!(!session.touch(2 * LOCAL_PROMPT + 1));
        let mut late = Session::new(2, 0, true);
        assert!(late.interrupt(SILENCE + GRACE - 1));
        assert!(!late.touch(SILENCE + GRACE));
    }

    #[test]
    fn repeated_disconnect_cannot_extend_grace() {
        let mut session = Session::new(1, 0, false);
        session.disconnect(1);
        session.disconnect(100);
        assert_eq!(session.phase(GRACE + 1), Phase::Expired);
    }
}
