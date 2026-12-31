//! Pairing attempt reservations use the caller's UTC ticks so the visible
//! expiry and the final consent check use the same clock.
use super::{Zeroizing, is_hex};
use p256::elliptic_curve::subtle::ConstantTimeEq;
use std::collections::VecDeque;

const MINUTE: i64 = 600_000_000;
pub const LIFETIME: i64 = 5 * MINUTE;

#[derive(Default)]
pub struct Gate {
    code: Option<Zeroizing<String>>,
    private: bool,
    expires: i64,
    failures: u8,
    attempts: VecDeque<i64>,
}

impl Gate {
    fn rotate(&mut self, now: i64) {
        if !self.private {
            loop {
                let fresh = Zeroizing::new(format!("{:06}", rand::random_range(0..1_000_000)));
                if self.code.as_ref() != Some(&fresh) {
                    self.code = Some(fresh);
                    break;
                }
            }
        }
        self.expires = now.saturating_add(LIFETIME);
        self.failures = 0;
    }

    pub fn open(&mut self, now: i64) {
        self.private = false;
        self.rotate(now);
    }

    pub fn open_private(&mut self, now: i64, secret: Option<&str>) -> bool {
        self.code = Some(Zeroizing::new(match secret {
            Some(s) if is_hex(s, 64) => s.into(),
            Some(_) => return false,
            None => hex::encode_upper(rand::random::<[u8; 32]>()),
        }));
        self.private = true;
        self.rotate(now);
        true
    }

    pub fn close(&mut self) {
        self.code = None;
        self.private = false;
    }

    pub fn current(&mut self, now: i64) -> (Option<&str>, i64) {
        if self.code.is_some() && now >= self.expires {
            self.rotate(now);
        }
        let visible = if self.private {
            None
        } else {
            self.code.as_deref().map(String::as_str)
        };
        (visible, self.expires)
    }

    pub fn reserve(&mut self, now: i64) -> Option<&str> {
        self.current(now);
        // Keep this rolling limit across every rotation, close and reopen.
        while self
            .attempts
            .front()
            .is_some_and(|at| now.saturating_sub(*at) >= 15 * MINUTE)
        {
            self.attempts.pop_front();
        }
        if self.failures >= 5 || self.attempts.len() >= 15 {
            return None;
        }
        let code = self.code.as_deref()?;
        self.attempts.push_back(now);
        self.failures += 1;
        Some(code)
    }

    pub fn complete(&mut self, now: i64, reserved: &str) -> bool {
        // Never rotate on completion. Consent does not extend an expired code.
        if now >= self.expires
            || !self
                .code
                .as_ref()
                .is_some_and(|code| bool::from(code.as_bytes().ct_eq(reserved.as_bytes())))
        {
            return false;
        }
        self.close();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_codes_are_hidden_and_attempts_survive_reopening() {
        let mut gate = Gate::default();
        for _ in 0..3 {
            assert!(gate.open_private(0, None));
            assert_eq!(gate.current(0), (None, LIFETIME));
            for _ in 0..5 {
                assert!(gate.reserve(0).is_some());
            }
            assert!(gate.reserve(0).is_none());
            gate.close();
        }
        gate.open(1);
        assert!(gate.reserve(1).is_none());
        let code = gate.reserve(15 * MINUTE).unwrap().to_owned();
        assert!(!gate.complete(15 * MINUTE + LIFETIME, &code));
        let next = gate.reserve(20 * MINUTE).unwrap().to_owned();
        assert_ne!(code, next);
        assert!(gate.complete(20 * MINUTE, &next));
        assert!(!gate.complete(20 * MINUTE, &next));
    }
}
