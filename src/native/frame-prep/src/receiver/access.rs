//! Private support requires a recent server authorization. The caller checks
//! the grant generation under the session lock before applying a response.
const TTL_MS: i64 = 25_000;
const CHECK_MS: i64 = 10_000;

pub(super) struct AccessLease {
    until: i64,
    next_check: i64,
}

impl AccessLease {
    pub(super) fn new(now: i64) -> Self {
        Self {
            until: now.saturating_add(TTL_MS),
            next_check: now,
        }
    }

    pub(super) fn valid(&self, now: i64) -> bool {
        now < self.until
    }

    pub(super) fn due(&mut self, now: i64) -> bool {
        if now < self.next_check {
            return false;
        }
        self.next_check = now.saturating_add(CHECK_MS);
        true
    }

    pub(super) fn renew(&mut self, now: i64, status: u16) -> bool {
        // Delayed replies cannot revive an expired grant. A transient failure
        // never moves the current deadline. Removal or revocation is immediate.
        if !self.valid(now) {
            return false;
        }
        match status {
            204 => self.until = now.saturating_add(TTL_MS),
            403 | 410 => self.until = now,
            _ => {}
        }
        self.valid(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renewal_requires_a_live_lease_and_an_affirmative_reply() {
        let mut lease = AccessLease::new(20);
        assert!(lease.due(20));
        assert!(!lease.due(10_019));
        assert!(lease.due(10_020));
        assert!(lease.renew(10_021, 503));
        assert!(lease.valid(25_019));
        assert!(!lease.renew(25_020, 204));
        for code in [403, 410] {
            let mut lease = AccessLease::new(0);
            assert!(lease.renew(10_000, 204));
            assert!(lease.valid(25_000));
            assert!(!lease.renew(25_001, code));
            assert!(!lease.valid(25_002));
        }
    }
}
