use crate::{
    Progress, Release, Tracker, active_stage,
    progress::format_bytes,
    reports::{self, Change, Follow, Reports},
};
use rd_controller::{Controller, Peer};
use rd_update_job::{digest_id, version};
use std::{
    collections::{HashMap, HashSet},
    io,
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// The controller image stays local. Enrolled updaters select their own release.
pub const LOCAL_TRIAL: bool = true;
pub const POLL_INTERVAL: Duration = Duration::from_secs(3);
const MAX_ACTIVE: usize = 4;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Blocked {
    UnverifiedHost,
    Busy,
    NewerDevice,
    NoTargets,
}

/// A feed-check intent bound to one approved computer and its independent updater.
/// It carries no path, program bytes, network route, command, credential or grant.
pub struct Check {
    batch: u64,
    fingerprint: String,
    updater: String,
}
impl Check {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn updater(&self) -> &str {
        &self.updater
    }
}

pub enum Acknowledgment {
    Requested,
    Rejected,
    NoReply,
}

enum Job {
    Queued,
    Requesting(Follow),
    Following(Follow),
}

pub struct Fleet {
    release: Release,
    verified_host: bool,
    rows: Vec<Peer>,
    active: Option<String>,
    jobs: HashMap<String, Job>,
    batch: u64,
    tracks: HashMap<String, Tracker>,
    next: Option<Instant>,
}

impl Fleet {
    pub fn new(release: Release) -> Self {
        Self {
            release,
            verified_host: false,
            rows: Vec::new(),
            active: None,
            jobs: HashMap::new(),
            batch: 0,
            tracks: HashMap::new(),
            next: None,
        }
    }

    /// The local version is a comparison baseline only. A feed check
    /// never sends the local executable or accepts a package location.
    pub fn installed(root: &std::path::Path, publisher: &str) -> io::Result<Self> {
        use rd_update_job::{Product, pin_file};
        let manifest = pin_file(&root.join("build-info.json"))?;
        if !(1..=65536).contains(&manifest.metadata()?.len()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let info: serde_json::Value = serde_json::from_reader(manifest)?;
        let hash = info["executableSha256"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidData)?;
        let version = env!("CARGO_PKG_VERSION");
        if info["localTrial"] != LOCAL_TRIAL || info["version"] != version {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let path = root.join("RemoteDebugger.exe");
        let held = pin_file(&path)?;
        let image = Product::verify(&path, version, hash, publisher)?;
        if image.standby != LOCAL_TRIAL {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut fleet = Self::new(Release::new(version, hash, held.metadata()?.len())?);
        fleet.verified_host = true;
        Ok(fleet)
    }

    /// Pass a fresh, authenticated rd-controller discovery result. An absent
    /// roster is not an empty roster. Do not reconcile on discovery errors.
    pub fn reconcile(&mut self, peers: &[Peer], active: Option<&str>) {
        self.active = active.map(str::to_owned);
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        for peer in peers {
            let id = peer.fingerprint.as_str();
            if !digest_id(id) || !seen.insert(id) {
                continue;
            }
            if active == Some(id) || !independent(peer) {
                self.jobs.remove(id);
            }
            let mut row = peer.clone();
            if self.jobs.contains_key(id)
                && let Some(previous) = self.selected(id)
            {
                row.state.clone_from(&previous.state);
                row.percent = previous.percent;
                row.detail.clone_from(&previous.detail);
            }
            rows.push(row);
        }
        self.jobs.retain(|id, _| seen.contains(id.as_str()));
        self.tracks.retain(|id, _| seen.contains(id.as_str()));
        self.rows = rows;
        if self.jobs.is_empty() {
            self.next = None;
        }
    }

    pub fn rows(&self) -> &[Peer] {
        &self.rows
    }
    pub fn selected(&self, id: &str) -> Option<&Peer> {
        self.rows.iter().find(|p| p.fingerprint == id)
    }
    pub fn progress(&self, id: &str) -> Option<Progress> {
        if !self.jobs.contains_key(id) || !active_stage(&self.selected(id)?.state) {
            return None;
        }
        self.tracks.get(id).map(Tracker::snapshot)
    }
    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }
    pub fn can_start(&self) -> bool {
        self.blocked().is_none()
    }
    pub fn blocked(&self) -> Option<Blocked> {
        if !self.verified_host {
            Some(Blocked::UnverifiedHost)
        } else if self.busy() {
            Some(Blocked::Busy)
        } else if self.newer_device() {
            Some(Blocked::NewerDevice)
        } else if !self.rows.iter().any(|p| self.eligible(p)) {
            Some(Blocked::NoTargets)
        } else {
            None
        }
    }

    fn newer_device(&self) -> bool {
        self.rows
            .iter()
            .any(|p| version(&p.version).is_ok_and(|v| v > self.release.number))
    }
    fn eligible(&self, peer: &Peer) -> bool {
        independent(peer)
            && peer.online
            && self.active.as_deref() != Some(&peer.fingerprint)
            && matches!(
                peer.state.as_str(),
                "available" | "legacy" | "failed" | "published" | "pending"
            )
    }

    /// Returns the selection to focus, if any.
    pub fn start(&mut self, selection: Option<&str>) -> Result<Option<String>, Blocked> {
        if let Some(reason) = self.blocked() {
            return Err(reason);
        }
        Ok(self.queue(selection, Instant::now()))
    }

    fn queue(&mut self, selection: Option<&str>, now: Instant) -> Option<String> {
        let ids: Vec<_> = self
            .rows
            .iter()
            .filter(|p| self.eligible(p))
            .map(|p| p.fingerprint.clone())
            .collect();
        self.batch = self.batch.wrapping_add(1);
        for id in &ids {
            let learned = self
                .tracks
                .get(id)
                .map(|t| t.timings().clone())
                .unwrap_or_default();
            self.tracks.insert(id.clone(), Tracker::new(learned));
            self.jobs.insert(id.clone(), Job::Queued);
            self.record(id, Change::State("hashing", ""), now);
            self.record(id, Change::State("queued", ""), now);
        }
        self.next = self.busy().then_some(now);
        if self.active.is_some() || selection.is_some_and(|id| self.jobs.contains_key(id)) {
            None
        } else {
            ids.into_iter().next()
        }
    }

    pub fn next_poll(&self) -> Option<Instant> {
        self.next
    }

    /// Consume one authenticated report snapshot for the whole batch. Never
    /// run this blocking read on the drawing thread. A transport outage leaves
    /// confirmed work pending and cannot turn an installation into a failure.
    pub fn poll(&mut self, controller: &Controller) -> io::Result<Vec<Check>> {
        if self.next.is_none_or(|due| Instant::now() < due) {
            return Ok(Vec::new());
        }
        let result = controller.update_reports();
        let now = Instant::now();
        self.expire(now);
        self.next = self.busy().then_some(now + POLL_INTERVAL);
        let raw = match result {
            Ok(data) => data,
            Err(error) => {
                if error.kind() == io::ErrorKind::PermissionDenied
                    || self.jobs.values().all(|job| matches!(job, Job::Queued))
                {
                    self.cancel();
                }
                return Err(error);
            }
        };
        Ok(self.observe(&reports::parse(&raw)?, now))
    }

    fn observe(&mut self, reports: &Reports<'_>, now: Instant) -> Vec<Check> {
        let mut requests = Vec::new();
        let ids: Vec<_> = self
            .rows
            .iter()
            .filter(|p| self.jobs.contains_key(&p.fingerprint))
            .map(|p| p.fingerprint.clone())
            .collect();
        for id in &ids {
            if let Some(Job::Following(follow)) = self.jobs.get_mut(id) {
                let mut changes = Vec::new();
                let done = follow.observe(&self.release, reports.get(id.as_str()), now, |v| {
                    changes.push(v)
                });
                for change in changes {
                    self.record(id, change, now);
                }
                if done {
                    self.jobs.remove(id);
                }
            }
        }
        let mut active = self
            .jobs
            .values()
            .filter(|j| !matches!(j, Job::Queued))
            .count();
        let newer = self.newer_device();
        for id in ids {
            if active >= MAX_ACTIVE {
                break;
            }
            if !matches!(self.jobs.get(&id), Some(Job::Queued)) {
                continue;
            }
            if newer {
                self.record(&id, Change::State("failed", "UpdateControllerFirst"), now);
                self.jobs.remove(&id);
                continue;
            }
            // Take a fresh baseline as each slot opens. Do not accidentally
            // attribute a receipt from the preceding queued interval to this job.
            if let Some(report) = reports.get(id.as_str()) {
                self.record(&id, Change::State("preparing", ""), now);
                self.jobs
                    .insert(id.clone(), Job::Requesting(Follow::new(report, now)));
                requests.push(Check {
                    batch: self.batch,
                    fingerprint: id,
                    updater: report.updater.into(),
                });
                active += 1;
            } else {
                self.record(&id, Change::State("pending", ""), now);
                self.jobs.remove(&id);
            }
        }
        self.next = self.busy().then_some(now + POLL_INTERVAL);
        requests
    }

    /// Call only after the authenticated controller has checked the reply.
    /// Stale acknowledgments cannot resume a cancelled or superseded batch.
    pub fn acknowledge(&mut self, check: Check, outcome: Acknowledgment) {
        let id = check.fingerprint;
        let Some(Job::Requesting(follow)) = self.jobs.get(&id) else {
            return;
        };
        if self.batch != check.batch || follow.updater != check.updater {
            return;
        }
        let now = Instant::now();
        let Some(Job::Requesting(mut follow)) = self.jobs.remove(&id) else {
            return;
        };
        match outcome {
            Acknowledgment::Requested => {
                follow.requested(now);
                self.jobs.insert(id.clone(), Job::Following(follow));
                self.record(&id, Change::State("checking", ""), now);
            }
            Acknowledgment::Rejected => {
                self.record(&id, Change::State("failed", "UpdateIncomplete"), now)
            }
            Acknowledgment::NoReply => {
                self.record(&id, Change::State("failed", "ConnectionNoReply"), now)
            }
        }
        if !self.busy() {
            self.next = None;
        }
    }

    fn expire(&mut self, now: Instant) {
        let timed_out: Vec<_> = self
            .jobs
            .iter()
            .filter_map(|(id, job)| match job {
                Job::Following(f) | Job::Requesting(f) if f.expired(now) => Some(id.clone()),
                _ => None,
            })
            .collect();
        for id in timed_out {
            self.record(&id, Change::State("pending", ""), now);
            self.jobs.remove(&id);
        }
    }

    /// Acknowledged updates continue independently on the remote PC.
    pub fn cancel(&mut self) {
        for (id, job) in std::mem::take(&mut self.jobs) {
            let change = if matches!(job, Job::Following(_)) {
                Change::State("pending", "")
            } else {
                Change::State("failed", "TransferPaused")
            };
            self.record(&id, change, Instant::now());
        }
        self.next = None;
    }

    fn record(&mut self, id: &str, change: Change<'_>, now: Instant) {
        let Some(row) = self.rows.iter_mut().find(|p| p.fingerprint == id) else {
            return;
        };
        let mut bytes = 0;
        row.detail.clear();
        row.percent = 0;
        let stage = match change {
            Change::State(stage, detail_key) => {
                row.detail.push_str(detail_key);
                stage
            }
            Change::Transfer(done) => {
                bytes = done;
                row.percent = (100 * done / self.release.size) as u8;
                row.detail = format_bytes(done, self.release.size);
                "transferring"
            }
            Change::Installed {
                state,
                number,
                hash,
            } => {
                row.version = number.into();
                row.sha256 = hash.into();
                row.last_seen_utc = OffsetDateTime::now_utc()
                    .format(&Rfc3339)
                    .unwrap_or_default();
                if state == "current" {
                    row.percent = 100;
                }
                state
            }
        };
        row.state = stage.into();
        if let Some(progress) = self.tracks.get_mut(id) {
            progress.report_at(stage, bytes, self.release.size, now);
        }
    }
}

fn independent(peer: &Peer) -> bool {
    peer.platform == "windows" && peer.independent_updater && digest_id(&peer.fingerprint)
}
