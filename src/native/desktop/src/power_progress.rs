//! Modeless progress windows live on the calling UI thread. The UI can keep
//! showing a completed operation after the controller has released its task.
mod paint;
mod window;

use crate::preferences::Language;
use std::time::{SystemTime, UNIX_EPOCH};
pub(super) use window::{is_open, open, update};

pub(super) const COUNTDOWN: i32 = 1;
pub(super) const RECONNECT: i32 = 2;
pub(super) const FINISH: i32 = 3;
pub(super) const STAGE: i32 = 4;
pub(super) const SHOW: i32 = 5;
pub(super) const HIDE: i32 = 6;
pub(super) const CLOSE: i32 = 7;

pub(super) struct Options {
    pub restart: bool,
    pub expectation: String,
    pub language: Language,
    pub dark: bool,
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Clock {
    #[default]
    Elapsed,
    Countdown,
    Reconnect,
    Finished,
}

#[derive(Default, Clone, Copy)]
struct Progress {
    started: i64,
    deadline: i64,
    clock: Clock,
    cancelled: bool,
    stage: usize,
}

#[derive(Debug, PartialEq)]
enum Action {
    Cancel,
    Close,
    None,
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Progress {
    fn update(&mut self, event: i32, now: i64, value: i64) -> bool {
        if self.clock == Clock::Finished {
            return false;
        }
        match event {
            COUNTDOWN | RECONNECT => {
                self.clock = if event == COUNTDOWN {
                    Clock::Countdown
                } else {
                    Clock::Reconnect
                };
                self.started = now;
                self.deadline = value;
            }
            FINISH => {
                self.clock = Clock::Finished;
                self.stage = 6;
            }
            STAGE if (0..=5).contains(&value) => self.stage = value as usize,
            _ => return false,
        }
        true
    }

    fn cancel(&mut self) -> Action {
        if self.clock == Clock::Finished {
            Action::Close
        } else if std::mem::replace(&mut self.cancelled, true) {
            Action::None
        } else {
            Action::Cancel
        }
    }

    fn button(self, lang: Language) -> &'static str {
        lang.text(match self.clock {
            Clock::Finished => "Close",
            Clock::Reconnect => "CancelReconnectWait",
            _ => "Cancel",
        })
    }

    fn clock_text(self, now: i64, restart: bool, lang: Language) -> String {
        if self.clock == Clock::Finished || (restart && self.clock == Clock::Elapsed) {
            return String::new();
        }
        let millis = match self.clock {
            Clock::Elapsed => now.saturating_sub(self.started),
            _ => self.deadline.saturating_sub(now),
        }
        .max(0);
        let seconds = if restart {
            millis.saturating_add(999)
        } else {
            millis
        } / 1000;
        let mmss = format!("{:02}:{:02}", seconds / 60 % 60, seconds % 60);
        let stamp = if self.clock == Clock::Countdown {
            mmss
        } else {
            format!("{:02}:{mmss}", seconds / 3600 % 24)
        };
        if restart {
            return stamp;
        }
        let key = match self.clock {
            Clock::Countdown => "PowerCountdownRemaining",
            Clock::Reconnect => "ReconnectTimeRemaining",
            _ => "PowerElapsed",
        };
        lang.text(key)
            .replace(r"{0:mm\:ss}", &stamp)
            .replace(r"{0:hh\:mm\:ss}", &stamp)
    }

    fn fraction(self, now: i64) -> f32 {
        if self.clock == Clock::Finished {
            return 1.;
        }
        let duration = self.deadline.saturating_sub(self.started);
        if duration <= 0 {
            return 0.;
        }
        self.deadline.saturating_sub(now).clamp(0, duration) as f32 / duration as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_can_retry_and_cancel_only_once_until_completion() {
        let mut p = Progress::default();
        p.update(COUNTDOWN, 0, 9_400);
        assert_eq!(p.clock_text(4_999, true, Language::English), "00:05");
        assert_eq!(p.fraction(10_000), 0.);
        p.update(RECONNECT, 30, 3_600_030);
        assert_eq!(p.clock_text(30, true, Language::English), "01:00:00");
        p.update(STAGE, 30, 3);
        p.update(STAGE, 60, 2);
        assert_eq!((p.stage, p.fraction(1_800_030)), (2, 0.5));
        assert_eq!(p.cancel(), Action::Cancel);
        assert_eq!(p.cancel(), Action::None);
        p.update(FINISH, 65, 0);
        assert!(!p.update(STAGE, 80, 0));
        assert_eq!((p.stage, p.fraction(80)), (6, 1.));
        assert_eq!(p.cancel(), Action::Close);
    }

    #[test]
    fn shutdown_clocks_resolve_each_localized_format() {
        for lang in [Language::English, Language::French, Language::Spanish] {
            let mut p = Progress::default();
            assert!(p.clock_text(5_500, false, lang).contains("00:00:05"));
            p.update(COUNTDOWN, 5_500, 60_500);
            assert!(p.clock_text(6_000, false, lang).contains("00:54"));
            p.update(RECONNECT, 5_500, 60_500);
            assert!(p.clock_text(6_000, false, lang).contains("00:00:54"));
            p.update(FINISH, 7_000, 0);
            assert!(p.clock_text(8_000, false, lang).is_empty());
        }
    }
}
