use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

/// The inner object for a single PC in the existing update-timings.dpapi JSON.
pub type Timings = HashMap<String, f64>;

#[test]
fn estimates_use_only_completed_steps_and_observed_transfer_speed() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    let mut t = Tracker::new(Timings::from([
        ("restarting".into(), 90.),
        ("preparing".into(), 12.),
    ]));
    t.report_at("preparing", 0, 0, start);
    assert_eq!(
        t.snapshot_at(at(2)).remaining,
        Some(Duration::from_secs(10))
    );
    t.report_at("transferring", 500, 1000, at(8));
    assert_eq!(t.timings()["preparing"], 10.);
    assert!(t.snapshot_at(at(8)).remaining.is_none());
    t.report_at("transferring", 750, 1000, at(10));
    assert_eq!(
        t.snapshot_at(at(10)).remaining,
        Some(Duration::from_secs(2))
    );
    assert!(t.snapshot_at(at(13)).remaining.is_none());
    t.report_at("restarting", 0, 0, at(15));
    assert_eq!(t.snapshot_at(at(20)).percent, None);
    assert_eq!(t.snapshot_at(at(20)).remaining, None);
    t.report_at("finalizing", 0, 0, at(23));
    t.report_at("failed", 0, 0, at(30));
    assert_eq!(t.timings()["restart"], 8.);
    assert!(!t.timings().contains_key("reconnect"));
    assert_eq!(format_eta(Duration::from_secs(3723)), "1:02:03");
}

fn estimated(stage: &str) -> bool {
    matches!(
        stage,
        "hashing" | "checking" | "preparing" | "verifying" | "restarting" | "finalizing"
    )
}

pub fn active_stage(stage: &str) -> bool {
    stage == "transferring" || estimated(stage)
}

fn completed(before: &str, after: &str) -> bool {
    match before {
        "hashing" => matches!(after, "queued" | "preparing"),
        "checking" => matches!(
            after,
            "available" | "legacy" | "busy" | "current" | "newer" | "conflict"
        ),
        "preparing" => matches!(
            after,
            "transferring" | "verifying" | "finalizing" | "complete" | "current"
        ),
        "transferring" => matches!(
            after,
            "verifying" | "restarting" | "finalizing" | "complete"
        ),
        "verifying" => matches!(after, "restarting" | "finalizing" | "complete"),
        "restarting" => matches!(after, "finalizing" | "complete" | "current"),
        "finalizing" => matches!(after, "complete" | "current"),
        _ => false,
    }
}

fn key(stage: &str) -> &str {
    match stage {
        // Earlier combined measurement boundaries must not be used here.
        "restarting" => "restart",
        "finalizing" => "reconnect",
        s => s,
    }
}

fn valid(seconds: f64) -> bool {
    (0.25..3600.).contains(&seconds)
}

pub fn format_eta(duration: Duration) -> String {
    let s = duration.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub(crate) fn format_bytes(done: u64, total: u64) -> String {
    let (a, b) = (done as f64, total as f64);
    if total >= 1 << 20 {
        format!("{:.1}/{:.1} MiB", a / 1048576., b / 1048576.)
    } else {
        format!("{:.0}/{:.0} KiB", a / 1024., b / 1024.)
    }
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub stage: &'static str,
    pub completed: Vec<&'static str>,
    /// None means an indeterminate bar. Never infer a percentage from elapsed time.
    pub percent: Option<u8>,
    pub remaining: Option<Duration>,
    pub estimated: bool,
    pub elapsed: Duration,
    pub restart_remaining: Option<Duration>,
    pub reconnect_remaining: Option<Duration>,
}

/// Times use one monotonic clock. The wall-clock stamps in relay reports
/// serve only to suppress repeats and are never used as a rate denominator.
#[derive(Clone, Debug)]
pub struct Tracker {
    stage: &'static str,
    started: Instant,
    samples: VecDeque<(Instant, u64)>,
    total: u64,
    completed: Vec<&'static str>,
    timings: Timings,
}

impl Tracker {
    pub fn new(mut timings: Timings) -> Self {
        timings.retain(|_, v| valid(*v));
        Self {
            stage: "",
            started: Instant::now(),
            samples: VecDeque::new(),
            total: 0,
            completed: Vec::new(),
            timings,
        }
    }

    pub fn timings(&self) -> &Timings {
        &self.timings
    }

    pub fn report(&mut self, stage: &'static str, bytes: u64, total: u64) {
        self.report_at(stage, bytes, total, Instant::now())
    }

    fn mark(&mut self, stage: &'static str) {
        if !self.completed.contains(&stage) {
            self.completed.push(stage);
        }
    }

    pub(crate) fn report_at(&mut self, stage: &'static str, bytes: u64, total: u64, now: Instant) {
        if stage != self.stage {
            if self.stage == "checking" && matches!(stage, "transferring" | "restarting") {
                self.mark("preparing");
            }
            if stage == "restarting" && matches!(self.stage, "checking" | "transferring") {
                self.mark("transferring");
                self.mark("verifying");
            } else if completed(self.stage, stage) {
                self.mark(self.stage);
            }
            let elapsed = now.saturating_duration_since(self.started).as_secs_f64();
            if estimated(self.stage) && completed(self.stage, stage) && valid(elapsed) {
                self.timings
                    .entry(key(self.stage).into())
                    .and_modify(|old| *old = (*old + elapsed) / 2.)
                    .or_insert(elapsed);
            }
            self.stage = stage;
            self.started = now;
            self.samples.clear();
        }
        if stage != "transferring" {
            return;
        }
        if total != self.total || self.samples.back().is_some_and(|&(_, last)| bytes < last) {
            self.samples.clear();
        }
        self.total = total;
        if self.samples.back().is_none_or(|&(_, last)| bytes != last) {
            self.samples.push_back((now, bytes));
        }
        // Keep one sample immediately preceding an eight-second rolling window.
        while self.samples.len() > 2
            && now.saturating_duration_since(self.samples[1].0) > Duration::from_secs(8)
        {
            self.samples.pop_front();
        }
    }

    /// Recent measured throughput, excluding the previous offset on a resumed file.
    pub fn bytes_per_second(&self) -> Option<f64> {
        self.rate(Instant::now())
    }

    fn rate(&self, now: Instant) -> Option<f64> {
        let &(first, initial) = self.samples.front()?;
        let &(last, bytes) = self.samples.back()?;
        let elapsed = now.saturating_duration_since(first).as_secs_f64();
        (elapsed >= 0.25
            && bytes > initial
            && now.saturating_duration_since(last) < Duration::from_secs(3))
        .then(|| (bytes - initial) as f64 / elapsed)
    }

    fn transfer(&self, now: Instant) -> (Option<u8>, Option<Duration>) {
        let Some(&(_, bytes)) = self.samples.back() else {
            return (Some(0), None);
        };
        if self.total == 0 {
            return (Some(0), None);
        }
        if bytes >= self.total {
            return (Some(100), Some(Duration::ZERO));
        }
        let percent = (100 * bytes as u128 / self.total as u128) as u8;
        let Some(rate) = self.rate(now) else {
            return (Some(percent), None);
        };
        let seconds = ((self.total - bytes) as f64 / rate).ceil();
        (Some(percent), Duration::try_from_secs_f64(seconds).ok())
    }

    pub fn snapshot(&self) -> Progress {
        self.snapshot_at(Instant::now())
    }

    pub(crate) fn snapshot_at(&self, now: Instant) -> Progress {
        let elapsed = now.saturating_duration_since(self.started);
        let estimate = |s: &str| {
            self.timings
                .get(key(s))
                .copied()
                .map(Duration::from_secs_f64)
        };
        let (percent, remaining) = match self.stage {
            "current" | "complete" => (Some(100), Some(Duration::ZERO)),
            "transferring" => self.transfer(now),
            s if estimated(s) => (
                None,
                estimate(s).filter(|v| *v > elapsed).map(|v| v - elapsed),
            ),
            _ => (Some(0), None),
        };
        let remaining_for = |s: &str| {
            if self.stage == s {
                remaining
            } else if self.completed.contains(&s)
                || matches!(self.stage, "current" | "complete" | "failed")
            {
                None
            } else {
                estimate(s)
            }
        };
        Progress {
            stage: self.stage,
            completed: self.completed.clone(),
            elapsed,
            estimated: estimated(self.stage),
            percent,
            remaining,
            restart_remaining: remaining_for("restarting"),
            reconnect_remaining: remaining_for("finalizing"),
        }
    }
}
