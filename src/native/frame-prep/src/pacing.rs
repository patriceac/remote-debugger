//! Sender policy. The host owns the monotonic clock, wake and cancellation.
const MAX_FPS: i32 = 30;
const INTERACTIVE_FPS: i32 = 60;

fn fps(requested: i32) -> i32 {
    requested.clamp(1, MAX_FPS)
}

// Blittable, zero-initialized once per stream or input reset. Keep both
// intervals so the sender can re-read the clock after an interrupted wait.
#[repr(C)]
#[derive(Default)]
pub struct Cadence {
    average_ms: f64,
    pub(super) interval_ms: f64,
    pub(super) interactive_ms: f64,
    pub(super) rate: i32,
    recovery: i32,
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_frame_observe(state: &mut Cadence, requested: i32, work_ms: f64) {
    let cap = fps(requested);
    if state.rate == 0 {
        state.rate = cap;
    } else if !work_ms.is_finite() || work_ms <= 0.0 {
        return;
    }
    if work_ms.is_finite() && work_ms > 0.0 {
        state.average_ms = if state.average_ms == 0.0 {
            work_ms
        } else {
            state.average_ms * 0.8 + work_ms * 0.2
        };
        let sustainable = (750.0 / state.average_ms).floor().clamp(1.0, cap as f64) as i32;
        if sustainable <= state.rate {
            state.rate = sustainable;
            state.recovery = 0;
        } else {
            state.recovery += 1;
            if state.recovery >= 3 {
                state.rate += (sustainable - state.rate + 1) / 2;
                state.recovery = 0;
            }
        }
    }
    state.interval_ms = 1000.0 / state.rate as f64;
    state.interactive_ms = if state.rate == MAX_FPS && work_ms <= 1000.0 / MAX_FPS as f64 {
        1000.0 / INTERACTIVE_FPS as f64
    } else {
        state.interval_ms
    };
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_frame_idle_ms(unchanged: i32, requested: i32, paced: i32) -> i32 {
    let rate = fps(if unchanged < 2 { requested } else { paced });
    let shift = (unchanged.wrapping_add(1).max(0) / 3).min(5);
    ((1000 / rate) << shift).min(1000)
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_frame_fallback(encode_ms: f64, rate: i32, slow: &mut i32) -> i32 {
    let budget = (1000.0 / fps(rate) as f64 * 0.75).max(50.0);
    *slow = if encode_ms > budget {
        slow.wrapping_add(1)
    } else {
        0
    };
    i32::from(*slow >= 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacing_recovers_in_half_steps_and_only_bursts_on_time_at_full_rate() {
        let mut state = Cadence::default();
        let mut observe = |ms| {
            rd_frame_observe(&mut state, 60, ms);
            (state.rate, state.interactive_ms < state.interval_ms)
        };
        assert_eq!(observe(0.0), (30, true));
        assert_eq!(observe(100.0), (7, false));
        assert_eq!(observe(10.0), (7, false));
        assert_eq!(observe(10.0), (7, false));
        assert_eq!(observe(10.0), (10, false));
        for _ in 0..20 {
            observe(10.0);
        }
        assert_eq!(observe(34.0), (30, false));
        assert_eq!(observe(-5.0), (30, false));
        assert_eq!(observe(20.0), (30, true));
        rd_frame_observe(&mut state, 3, 5.0);
        assert_eq!(state.rate, 3);
        assert_eq!(state.interactive_ms, state.interval_ms);
    }

    #[test]
    fn idle_uses_requested_rate_twice_and_fallback_requires_three_strict_overruns() {
        assert_eq!(rd_frame_idle_ms(1, 24, 5), 41);
        assert_eq!(rd_frame_idle_ms(2, 24, 5), 400);
        assert_eq!(rd_frame_idle_ms(30, 24, 5), 1000);
        let mut slow = 0;
        for (ms, fps, expected) in [
            (51., 30, 0),
            (50., 30, 0),
            (151., 5, 0),
            (151., 5, 0),
            (51., 30, 1),
        ] {
            assert_eq!(rd_frame_fallback(ms, fps, &mut slow), expected);
        }
    }
}
