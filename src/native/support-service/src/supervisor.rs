//! The service serializes standby delivery and parking with worker ownership.
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

#[derive(Default)]
pub struct Standby {
    active_until: u64,
    last_delivery: Option<u64>,
    parking: bool,
}

impl Standby {
    pub fn start(&mut self) {
        *self = Self {
            active_until: unsafe { GetTickCount64() }.saturating_add(10_000),
            ..Self::default()
        };
    }

    pub fn keep_active(&mut self) {
        self.active_until = unsafe { GetTickCount64() }.saturating_add(30_000);
    }

    pub fn delivered(&mut self) {
        self.last_delivery = Some(unsafe { GetTickCount64() });
    }

    fn park_at(&mut self, now: u64, pending: i32, enabled: bool) -> bool {
        let fresh = self
            .last_delivery
            .and_then(|at| now.checked_sub(at))
            .is_some_and(|age| age < 5_000);
        if now < self.active_until
            || !(-1..=0).contains(&pending)
            || enabled && (pending < 0 || !fresh)
        {
            return false;
        }
        self.parking = true;
        true
    }

    pub fn try_park(&mut self, enabled: bool) -> bool {
        self.park_at(
            unsafe { GetTickCount64() },
            crate::pending_deliveries(),
            enabled,
        )
    }

    fn accepts(&self, enabled: bool, pending: i32) -> bool {
        !self.parking && enabled && (-1..12).contains(&pending)
    }

    pub fn accepting(&self, enabled: bool) -> bool {
        self.accepts(enabled, crate::pending_deliveries())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn park_only_with_a_fresh_idle_receiver_and_close_admission_atomically() {
        let mut state = Standby {
            active_until: 10_000,
            last_delivery: Some(9_000),
            parking: false,
        };
        assert!(!state.park_at(9_999, 0, true));
        state.active_until = 40_000;
        assert!(!state.park_at(40_000, 0, true));
        state.last_delivery = Some(40_001);
        assert!(!state.park_at(40_002, 1, true));
        assert!(!state.park_at(40_002, -1, true));
        assert!(state.accepts(true, 0));
        assert!(!state.accepts(true, 12));
        assert!(!state.accepts(false, 0));
        assert!(state.park_at(40_002, 0, true));
        assert!(!state.accepts(true, 0));
    }
}
