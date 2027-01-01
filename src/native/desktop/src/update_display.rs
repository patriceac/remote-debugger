//! Take control progress and signed-feed checks for enrolled Windows devices.
use crate::{draw::*, model::*, preferences::Language};
use rd_update_ui::{Activity, DeviceUpdate, Progress, Tracker, format_eta};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

const TITLES: [&str; 5] = [
    "ConnectionPrepare",
    "ConnectionTransfer",
    "ConnectionVerify",
    "ConnectionRestart",
    "ConnectionReconnect",
];

#[derive(Default)]
pub struct Updates {
    pub(super) fleet: Option<rd_update_ui::Fleet>,
    pub(super) checking: bool,
    restarts: Vec<(String, f64)>,
    rows: HashMap<String, Row>,
    pending: HashSet<String>,
    last_frame: Option<Instant>,
    next_poll: Option<Instant>,
}

struct Row {
    updater: String,
    activity: Activity,
    tracker: Tracker,
    candidate: Option<rd_update_ui::Receipt>,
    start: Instant,
}

impl Row {
    fn new(updater: String, activity: Activity, timings: rd_update_ui::Timings) -> Self {
        let mut tracker = Tracker::new(timings);
        // A confirmed download implies preparation, and an installation
        // receipt implies transfer and verification. Do not invent durations.
        tracker.report("checking", 0, 0);
        Self {
            updater,
            activity,
            tracker,
            candidate: None,
            start: Instant::now(),
        }
    }

    fn observe(&mut self, activity: Activity, receipt: &rd_update_ui::Receipt) {
        if let Activity::Downloading { bytes, .. } = activity
            && !matches!(self.activity, Activity::Downloading{bytes: old,..} if old <= bytes)
        {
            *self = Self::new(
                std::mem::take(&mut self.updater),
                activity,
                self.tracker.timings().clone(),
            );
        }
        self.activity = activity;
        match activity {
            Activity::Downloading { bytes, total, .. } => {
                self.tracker
                    .report("transferring", bytes, total.unwrap_or(0))
            }
            Activity::Installing => {
                if self.candidate.as_ref().is_some_and(|old| old.image != receipt.image) {
                    self.tracker = Tracker::new(self.tracker.timings().clone());
                    self.start = Instant::now();
                }
                self.candidate = Some(receipt.clone());
                self.tracker.report("restarting", 0, 0);
            }
            Activity::Unconfirmed => unreachable!(),
        }
    }

    fn progress(&self) -> Progress {
        let mut p = self.tracker.snapshot();
        // An independent download can target another published build. Its
        // total is unknown unless the exact image digest was matched.
        p.percent = self.activity.percent();
        p
    }

    fn bytes(&self, language: Language) -> String {
        let Activity::Downloading { bytes, total, .. } = self.activity else {
            return String::new();
        };
        let size = match total {
            Some(n) if n < 1 << 20 => {
                format!("{:.0}/{:.0} KiB", bytes as f64 / 1024., n as f64 / 1024.)
            }
            Some(n) => format!(
                "{:.1}/{:.1} MiB",
                bytes as f64 / 1048576.,
                n as f64 / 1048576.
            ),
            None => format!("{:.1} MiB", bytes as f64 / 1048576.),
        };
        if matches!(language, Language::French | Language::Spanish) {
            size.replace('.', ",")
        } else {
            size
        }
    }

    fn explanation(&self, language: Language) -> String {
        match self.activity {
            Activity::Downloading { .. } => match self.activity.percent() {
                Some(n) => format!("{n}% · {}", self.bytes(language)),
                None => self.bytes(language),
            },
            _ => language.text("ConnectionWaitingForComputer").to_owned(),
        }
    }
}

impl Updates {
    pub(super) fn can_update_all(&self) -> bool {
        !self.checking && self.fleet.as_ref().is_some_and(rd_update_ui::Fleet::can_start)
    }

    pub fn take_restarts(&mut self) -> Vec<(String, f64)> {
        std::mem::take(&mut self.restarts)
    }

    pub fn active(&self) -> bool {
        !self.rows.is_empty()
    }

    pub fn schedule_poll(&mut self) {
        self.next_poll = self
            .active()
            .then(|| Instant::now() + Duration::from_secs(3));
    }

    pub fn start_poll(&mut self, now: Instant) -> bool {
        self.next_poll.take_if(|due| now >= *due).is_some()
    }

    /// Match the WinForms 50 ms activity repaint using the existing UI tick.
    pub fn animating(&mut self) -> bool {
        if !self.active()
            || self
                .last_frame
                .is_some_and(|at| at.elapsed() < Duration::from_millis(50))
        {
            return false;
        }
        self.last_frame = Some(Instant::now());
        true
    }

    // A finished, missing or replaced updater needs a fresh device snapshot.
    fn apply(&mut self, roster: &Roster, reports: Vec<DeviceUpdate>) -> bool {
        let approved: HashSet<_> = roster
            .devices
            .iter()
            .filter(|d| !d.android)
            .map(|d| d.fingerprint.as_str())
            .collect();
        let mut old = std::mem::take(&mut self.rows);
        let mut unmatched = old.len();
        self.pending.retain(|id| approved.contains(id.as_str()));
        for report in reports {
            let id = report.fingerprint;
            if !approved.contains(id.as_str()) {
                continue;
            }
            let previous = old.remove(&id);
            self.pending.remove(&id);
            match report.activity {
                Some(Activity::Unconfirmed) => {
                    self.pending.insert(id);
                }
                Some(activity) => {
                    let mut row = match previous {
                        Some(row) if row.updater == report.updater => {
                            unmatched -= 1;
                            row
                        }
                        _ => Row::new(report.updater, activity, report.timings),
                    };
                    row.observe(activity, &report.last_report);
                    self.rows.insert(id, row);
                }
                None => {
                    if let Some(row) = previous
                        && row.updater == report.updater
                        && row.activity == Activity::Installing
                        && report.last_report.outcome == rd_update_ui::Outcome::Installed
                        && row.candidate.as_ref().is_some_and(|candidate| {
                            candidate.image == report.last_report.image
                                && report.last_report.at > candidate.at
                        })
                    {
                        self.restarts
                            .push((id, row.tracker.snapshot().elapsed.as_secs_f64()));
                    }
                }
            }
        }
        // A failed read during an update must not claim success or failure.
        self.pending
            .extend(old.into_keys().filter(|id| approved.contains(id.as_str())));
        self.schedule_poll();
        unmatched != 0
    }
}

fn numbers(l: Language, p: &Progress) -> String {
    if let Some(percent) = p.percent {
        let eta = p
            .remaining
            .map(format_eta)
            .unwrap_or_else(|| l.text("CalculatingTransferEta").to_owned());
        return l
            .text("MeasuredUpdateProgress")
            .replace("{0}", &percent.to_string())
            .replace("{1}", &eta);
    }
    let elapsed = l.text("ElapsedTime").replace("{0}", &format_eta(p.elapsed));
    if let Some(left) = p.remaining {
        format!(
            "{elapsed} · {}",
            l.text("EstimatedUpdateProgress")
                .replace("{0}", &format_eta(left))
        )
    } else {
        elapsed
    }
}

fn two_lines(c: &Canvas, b: Rect, title: &str, detail: &str, px: i32) {
    let Rect(x, y, w, h) = b;
    if detail.is_empty() {
        c.text(b, title, px, false, c.colors.text, LEFT);
    } else {
        let top = y + (h - 48).max(0) / 2;
        c.text(Rect(x, top, w, 24), title, px, false, c.colors.text, LEFT);
        c.text(
            Rect(x, top + 24, w, 24),
            detail,
            15,
            false,
            c.colors.muted,
            LEFT,
        );
    }
}

fn summary(l: Language, sync: usize, online: usize, offline: usize) -> String {
    let mut parts = Vec::new();
    if sync > 0 {
        parts.push(
            l.text("ConnectionSyncCount")
                .replace("{0}", &sync.to_string()),
        );
    }
    if online > 0 {
        parts.push(
            l.text("ConnectionOnlineCount")
                .replace("{0}", &online.to_string()),
        );
    }
    if offline > 0 || online + sync == 0 {
        parts.push(
            l.text("ConnectionOfflineCount")
                .replace("{0}", &offline.to_string()),
        );
    }
    parts.join(" · ")
}

impl View {
    pub fn apply_updates(&mut self, reports: Vec<DeviceUpdate>) -> bool {
        let before = self.selected_updating();
        let refresh = self.updates.apply(&self.roster, reports);
        if before != self.selected_updating() {
            self.right_scroll = 0;
        }
        refresh
    }

    fn update_row(&self, d: &Device) -> Option<&Row> {
        if d.android || self.is_connected_device(d) {
            return None;
        }
        self.updates.rows.get(&d.fingerprint)
    }
    pub fn updating(&self, d: &Device) -> bool {
        self.update_row(d).is_some()
    }
    pub fn selected_updating(&self) -> bool {
        self.roster.current().is_some_and(|d| self.updating(d))
    }

    /// Mirrors the existing progress track's accessible name without
    /// advancing the tracker or performing I/O when a screen reader asks.
    pub fn update_announcement(&self, d: &Device) -> Option<String> {
        if let Some(row) = self.update_row(d) {
            let p = row.progress();
            return Some(format!(
                "{} · {}",
                self.text(rd_update_ui::stage_key(p.stage)),
                numbers(self.language, &p)
            ));
        }
        (d.online && self.updates.pending.contains(&d.fingerprint) && !self.is_connected_device(d))
            .then(|| self.text("ConnectionConfirmationPending").to_owned())
    }

    pub fn update_summary(&self) -> String {
        let mut sync = 0;
        let mut online = 0;
        for d in &self.roster.devices {
            if self.updating(d) {
                sync += 1
            } else if d.online {
                online += 1
            }
        }
        summary(
            self.language,
            sync,
            online,
            self.roster.devices.len() - sync - online,
        )
    }

    pub fn draw_update_status(&self, c: &Canvas, d: &Device, b: Rect, px: i32) {
        let Rect(x, y, w, h) = b;
        let p = c.colors;
        if let Some(row) = self.update_row(d) {
            let angle = (row.start.elapsed().as_millis() % 1200) as f32 * 0.3 - 90.;
            let ring = [0., 0., 26., 26.];
            let top = y + h / 2 - 13;
            Shape::new(c, x, top, 1., if p.dark { p.border } else { 0xbce4e8 }, 3.)
                .ellipse(0., 0., 26., 26.);
            Shape::new(c, x, top, 1., TEAL, 3.).arc(ring, angle, 230.);
            let progress = row.progress();
            let mut detail = numbers(self.language, &progress);
            if let Activity::Downloading { .. } = row.activity {
                detail.push_str(" · ");
                detail.push_str(&row.bytes(self.language));
            }
            return two_lines(
                c,
                Rect(x + 38, y, w - 38, h),
                self.text(rd_update_ui::stage_key(progress.stage)),
                &detail,
                17,
            );
        }
        c.dot(
            Rect(x, y + 17, 13, 13),
            if d.online { TEAL } else { p.muted },
        );
        let status = if self.is_connected_device(d) {
            if self.status.reconnecting {
                "Reconnecting"
            } else {
                "Connected"
            }
        } else if d.online && self.updates.pending.contains(&d.fingerprint) {
            "ConnectionConfirmationPending"
        } else {
            d.state
        };
        c.text(
            Rect(x + 24, y, w - 24, h),
            self.text(status),
            px,
            false,
            p.text,
            LEFT,
        );
    }

    pub fn draw_update_version(&self, c: &Canvas, d: &Device, b: Rect, px: i32) {
        let mut version = d.version.split('.').take(3).collect::<Vec<_>>().join(".");
        if version.is_empty() {
            version.push('—');
        }
        if let Some(row) = self.update_row(d) {
            if let Some(target) = &row.candidate {
                version.push_str(" → ");
                version.push_str(&target.image.version.split('.').take(3).collect::<Vec<_>>().join("."));
            }
            two_lines(
                c,
                b,
                &version,
                self.text("ConnectionConfirmationPending"),
                17,
            )
        } else {
            c.text(b, &version, px, false, c.colors.text, LEFT)
        }
    }

    /// The progress stack replaces the ordinary connection controls and
    /// history for the selected updating device. Its caller owns clipping.
    pub fn draw_update_details(
        &mut self,
        c: &Canvas,
        d: &Device,
        x: i32,
        top: i32,
        w: i32,
        h: i32,
    ) -> bool {
        let Some(row) = self.update_row(d) else {
            return false;
        };
        let p = c.colors;
        let progress = row.progress();
        let explanation = row.explanation(self.language);
        let phase = row.start.elapsed().as_millis();
        c.text(
            Rect(x + 98, top + 64, w - 98, 24),
            self.text("ConnectionAgentUpdate"),
            16,
            false,
            p.muted,
            LEFT,
        );
        self.button(
            c,
            Rect(x + w - 46, top + 11, 46, 36),
            Action::DeviceMenu,
            "",
            "More",
            false,
            false,
        );
        c.fill(Rect(x, top + 105, w, 1), p.border);
        let mut y = top + 126;
        for (text, size, bold, col) in [
            (
                self.text(rd_update_ui::stage_key(progress.stage)),
                29,
                true,
                p.text,
            ),
            (explanation.as_str(), 17, false, p.muted),
        ] {
            let height = c
                .measure(text, size, bold, w)
                .1
                .max(if bold { 38 } else { 24 });
            c.text(Rect(x, y, w, height), text, size, bold, col, WRAP);
            y += height;
        }
        y += 16;
        let track = Rect(x, y, w, 12);
        c.round(track, 6., p.border, None);
        let fill = fill_bounds(track, progress.percent, phase);
        if fill.2 > 0 {
            let saved = c.clip(fill);
            c.round(track, 6., TEAL, None);
            c.unclip(saved);
        }
        y += 28;
        let left = w * 45 / 100;
        let remaining = if progress.estimated {
            "ConnectionEstimatedRemaining"
        } else {
            "ConnectionRemaining"
        };
        for (at, width, key, value) in [
            (x, left, "ConnectionElapsed", format_eta(progress.elapsed)),
            (x + left, w - left, remaining, eta(progress.remaining)),
        ] {
            c.text(
                Rect(at, y, width, 22),
                self.text(key),
                15,
                false,
                p.muted,
                LEFT,
            );
            c.text(Rect(at, y + 22, width, 41), &value, 30, true, p.text, LEFT);
        }
        y += 71;
        timeline(c, self.language, x, y, w, &progress);
        y += TITLES.len() as i32 * 52;
        self.body_height = (y + self.right_scroll + 68 - h).max(0);
        true
    }
}

fn fill_bounds(track: Rect, percent: Option<u8>, phase: u128) -> Rect {
    let Rect(x, y, w, h) = track;
    if let Some(n) = percent {
        return Rect(x, y, w * n.min(100) as i32 / 100, h);
    }
    let width = (w / 4).max(1);
    Rect(x + (w - width) * (phase % 2000) as i32 / 2000, y, width, h)
}

fn eta(value: Option<Duration>) -> String {
    value.map(format_eta).unwrap_or_else(|| "—".into())
}

fn index(stage: &str) -> usize {
    match stage {
        "idle" | "hashing" | "preparing" | "checking" => 0,
        "transferring" => 1,
        "verifying" => 2,
        "restarting" => 3,
        "finalizing" | "complete" => 4,
        _ => usize::MAX,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Active,
    Complete,
    Pending,
}

fn step(p: &Progress, i: usize) -> Step {
    if p.stage == "complete" {
        Step::Complete
    } else if index(p.stage) == i {
        Step::Active
    } else if p.completed.iter().any(|s| index(s) == i) {
        Step::Complete
    } else {
        Step::Pending
    }
}

fn step_label(l: Language, p: &Progress, i: usize) -> String {
    let state = step(p, i);
    let status = l.text(match state {
        Step::Active => "ConnectionInProgress",
        Step::Complete => "ConnectionComplete",
        Step::Pending => "ConnectionPending",
    });
    if i < 3 || state == Step::Complete {
        return status.into();
    }
    let value = eta(if i == 3 {
        p.restart_remaining
    } else {
        p.reconnect_remaining
    });
    let left = if state == Step::Active && value != "—" {
        l.text("ConnectionTimeLeft").replace("{0}", &value)
    } else {
        value
    };
    format!("{status} · {left}")
}

fn timeline(c: &Canvas, l: Language, x: i32, y: i32, w: i32, p: &Progress) {
    let colors = c.colors;
    let pending = if colors.dark { colors.border } else { 0xcfdce2 };
    for i in 1..TITLES.len() {
        let color = if step(p, i) == Step::Pending {
            pending
        } else {
            0x069ca8
        };
        Shape::new(c, x, y + i as i32 * 52, 1., color, 2.).line(22., -35., 22., 17.);
    }
    for (i, key) in TITLES.iter().enumerate() {
        let at = y + i as i32 * 52;
        let state = step(p, i);
        let accent = 0x0097a5;
        let color = if state == Step::Pending {
            pending
        } else {
            accent
        };
        {
            let g = Shape::new(c, x, at, 1., color, 2.);
            g.disc(
                [9., 4., 26., 26.],
                if state == Step::Complete {
                    accent
                } else {
                    colors.canvas
                },
            );
            g.ellipse(9., 4., 26., 26.);
        }
        if state == Step::Complete {
            Shape::new(c, x, at, 1., WHITE, 1.6).chain(&[(16, 17), (20, 21), (28, 12)]);
        }
        c.text(
            Rect(x + 60, at, w - 60, 25),
            l.text(key),
            17,
            false,
            if colors.dark { colors.text } else { 0x0b152b },
            LEFT,
        );
        c.text(
            Rect(x + 60, at + 26, w - 60, 22),
            &step_label(l, p, i),
            15,
            false,
            if colors.dark { colors.muted } else { 0x6c86ab },
            LEFT,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rd_update_ui::{Image, Outcome, Receipt};
    use time::OffsetDateTime;

    fn sample(activity: Option<Activity>) -> DeviceUpdate {
        DeviceUpdate {
            fingerprint: "A".repeat(64),
            updater: "B".repeat(64),
            timings: Default::default(),
            last_report: Receipt {
                at: OffsetDateTime::UNIX_EPOCH,
                outcome: if activity == Some(Activity::Installing) {
                    Outcome::Installing
                } else {
                    Outcome::Ready
                },
                image: Image {
                    version: "0.12.6".into(),
                    sha256: "C".repeat(64),
                },
                updater_version: "1.2.0".into(),
            },
            activity,
        }
    }

    #[test]
    fn only_a_matching_installation_receipt_completes_a_restart() {
        let mut updates = Updates::default();
        let mut roster = Roster::default();
        let installing = sample(Some(Activity::Installing));
        roster.devices.push(Device {
            fingerprint: installing.fingerprint.clone(),
            ..Device::default()
        });
        let mut done = sample(None);
        done.last_report.outcome = Outcome::Installed;
        done.last_report.at += time::Duration::seconds(10);
        updates.apply(&roster, vec![installing.clone()]);
        updates.apply(&roster, vec![done.clone()]);
        assert_eq!(updates.take_restarts().len(), 1);
        updates.apply(&roster, vec![installing]);
        done.last_report.image.sha256 = "D".repeat(64);
        updates.apply(&roster, vec![done]);
        assert!(updates.take_restarts().is_empty());
    }

    #[test]
    fn idle_summary_and_unconfirmed_activity_preserve_the_normal_list() {
        let en = Language::English;
        assert_eq!(summary(en, 0, 0, 0), "0 offline");
        assert_eq!(summary(en, 0, 2, 1), "2 online · 1 offline");
        assert_eq!(summary(en, 1, 1, 0), "1 synchronizing · 1 online");
        let mut updates = Updates::default();
        let mut receipt = sample(Some(Activity::Installing));
        receipt.timings.insert("restart".into(), 30.);
        receipt.timings.insert("reconnect".into(), 7.);
        let id = receipt.fingerprint.clone();
        let mut roster = Roster::default();
        updates.apply(&roster, vec![receipt.clone()]);
        assert!(!updates.active());
        roster.devices.push(Device {
            fingerprint: id.clone(),
            ..Device::default()
        });
        updates.apply(&roster, vec![receipt]);
        assert!(updates.active() && updates.animating());
        let estimate = updates.rows[&id].progress();
        assert!(estimate.estimated && estimate.restart_remaining.is_some());
        assert_eq!(estimate.reconnect_remaining, Some(Duration::from_secs(7)));
        assert_eq!(estimate.percent, None);
        assert!(updates.apply(&roster, vec![]));
        assert!(!updates.active() && updates.pending.contains(&id));
        updates.apply(&roster, vec![sample(None)]);
        assert!(updates.pending.is_empty());
    }

    #[test]
    fn only_a_finished_or_changed_updater_needs_another_discovery() {
        let mut updates = Updates::default();
        let first = sample(Some(Activity::Installing));
        let mut other = first.clone();
        other.fingerprint = "D".repeat(64);
        other.updater = "E".repeat(64);
        let mut roster = Roster::default();
        for item in [&first, &other] {
            roster.devices.push(Device {
                fingerprint: item.fingerprint.clone(),
                ..Device::default()
            });
        }
        assert!(!updates.apply(&roster, vec![first.clone(), other.clone()]));
        let due = updates.next_poll.unwrap();
        assert!(!updates.start_poll(due - Duration::from_millis(1)));
        assert!(updates.start_poll(due));
        assert!(!updates.start_poll(due + Duration::from_secs(30)));
        assert!(!updates.apply(&roster, vec![first, other.clone()]));
        assert!(updates.apply(&roster, vec![sample(None), other.clone()]));
        assert!(updates.active());
        other.updater = "F".repeat(64);
        assert!(updates.apply(&roster, vec![other.clone()]));
        other.activity = Some(Activity::Unconfirmed);
        assert!(updates.apply(&roster, vec![other]));
        assert!(updates.next_poll.is_none());
    }

    #[test]
    fn transfer_uses_measured_totals_only_and_the_original_five_localized_steps() {
        let track = Rect(8, 50, 400, 12);
        assert_eq!(fill_bounds(track, None, 1000), Rect(158, 50, 100, 12));
        assert_eq!(fill_bounds(track, Some(25), 1000), Rect(8, 50, 100, 12));
        let transfer = |total| Activity::Downloading {
            at: OffsetDateTime::UNIX_EPOCH,
            bytes: 16 << 20,
            total,
        };
        let receipt = sample(None).last_report;
        let mut row = Row::new("B".repeat(64), transfer(None), Default::default());
        row.observe(transfer(None), &receipt);
        assert_eq!(row.progress().percent, None);
        assert_eq!(row.explanation(Language::English), "16.0 MiB");
        row.observe(transfer(Some(64 << 20)), &receipt);
        assert_eq!(row.progress().percent, Some(25));
        assert_eq!(row.explanation(Language::French), "25% · 16,0/64,0 MiB");
        assert_eq!(step(&row.progress(), 1), Step::Active);
        row.observe(Activity::Installing, &receipt);
        let p = row.progress();
        assert_eq!(
            std::array::from_fn::<_, 5, _>(|i| step(&p, i)),
            [
                Step::Complete,
                Step::Complete,
                Step::Complete,
                Step::Active,
                Step::Pending
            ]
        );
        for l in [Language::English, Language::French, Language::Spanish] {
            for (i, key) in TITLES.iter().enumerate() {
                assert_ne!(l.text(key), *key);
                assert!(!step_label(l, &p, i).contains('{'));
            }
            assert!(!numbers(l, &p).contains('{'));
        }
    }
}
