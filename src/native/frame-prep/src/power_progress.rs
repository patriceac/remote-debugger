//! Presentation state for one power progress window. All timestamps are UTC
//! ticks supplied by the UI thread. A retry may return from sign-in to waiting.

#[derive(Default)]
#[repr(C)]
pub struct Progress {
    started: i64,
    deadline: i64,
    duration: i64,
    ticks: i64,
    fraction: f32,
    clock: i32,
    cancelled: i32,
    stage: i32,
    heading: i32,
    note: i32,
}

const COUNTDOWN: i32 = 1;
const RECONNECT: i32 = 2;
const FINISHED: i32 = 3;
const STAGE: i32 = 4;
const CANCEL: i32 = 5;
const TICK: i32 = 6;

// Keep in sync with PowerProgressForm.Progress. Only a user action can
// return Cancel (1) or Close (2). Completion also stops any late timer tick.
#[unsafe(no_mangle)]
pub extern "system" fn rd_power_progress(
    p: &mut Progress,
    event: i32,
    now: i64,
    value: i64,
) -> i32 {
    if p.clock == FINISHED {
        return if event == CANCEL { 2 } else { 0 };
    }
    match event {
        COUNTDOWN | RECONNECT => {
            p.clock = event;
            p.deadline = value;
            p.duration = value.saturating_sub(now);
        }
        FINISHED => {
            p.clock = FINISHED;
            p.stage = 6;
            p.heading = 3;
            p.note = 2;
            p.fraction = 1.0;
            p.ticks = 0;
            return 0;
        }
        STAGE if (0..=5).contains(&value) => {
            p.stage = value as i32;
            p.heading = p.stage.min(2);
            p.note = (p.stage - 2).clamp(0, 2);
            return 0;
        }
        CANCEL if p.cancelled == 0 => {
            p.cancelled = 1;
            return 1;
        }
        TICK => (),
        _ => return 0,
    }
    p.ticks = if p.clock == 0 {
        now.saturating_sub(p.started)
    } else {
        p.deadline.saturating_sub(now).max(0)
    };
    p.fraction = if p.duration > 0 {
        (p.ticks as f64 / p.duration as f64).min(1.0) as f32
    } else {
        0.0
    };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_can_retry_and_cancel_only_once_until_completion() {
        let mut p = Progress::default();
        rd_power_progress(&mut p, COUNTDOWN, 10, 20);
        rd_power_progress(&mut p, TICK, 21, 0);
        assert_eq!((p.ticks, p.fraction), (0, 0.0));
        rd_power_progress(&mut p, RECONNECT, 30, 90);
        rd_power_progress(&mut p, STAGE, 30, 3);
        assert_eq!((p.heading, p.note), (2, 1));
        rd_power_progress(&mut p, STAGE, 60, 2);
        rd_power_progress(&mut p, TICK, 60, 0);
        assert_eq!((p.note, p.ticks, p.fraction), (0, 30, 0.5));
        assert_eq!(rd_power_progress(&mut p, CANCEL, 60, 0), 1);
        assert_eq!(rd_power_progress(&mut p, CANCEL, 60, 0), 0);
        rd_power_progress(&mut p, FINISHED, 65, 0);
        rd_power_progress(&mut p, TICK, 80, 0);
        assert_eq!((p.stage, p.fraction), (6, 1.0));
        assert_eq!(rd_power_progress(&mut p, CANCEL, 80, 0), 2);
    }
}
