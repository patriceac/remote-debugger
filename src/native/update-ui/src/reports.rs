use crate::Release;
pub(crate) mod observation;
use rd_controller::{Controller, Peer};
use rd_update_job::{digest_id, version};
use serde_json::Value;
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    io,
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const CHUNK: u64 = 16 << 20;
const SILENCE: Duration = Duration::from_secs(30 * 60);

/// Read-only CLI envelope. The controller checks the signed origin and limits
/// the result to the current user's approved remote Windows device roster.
pub fn updater_status(controller: &Controller) -> io::Result<Value> {
    status_envelope(controller.update_reports()?)
}

fn status_envelope(mut devices: Value) -> io::Result<Value> {
    for row in parse(&devices)?.values() {
        crate::local::receipt(row.data, "reportedUtc")?;
        row.download()?;
    }
    // Keep the existing public schema even if the relay grows new fields.
    for row in devices.as_array_mut().ok_or(io::ErrorKind::InvalidData)? {
        row.as_object_mut()
            .ok_or(io::ErrorKind::InvalidData)?
            .retain(|key, _| {
                matches!(
                    key.as_str(),
                    "fingerprint"
                        | "updater"
                        | "reportedUtc"
                        | "version"
                        | "updaterVersion"
                        | "state"
                        | "sha256"
                        | "downloadSha256"
                        | "downloadedBytes"
                        | "progressUtc"
                )
            });
    }
    Ok(serde_json::json!({"ok":true,"devices":devices}))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn stamp(value: &Value, key: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text(value, key), &Rfc3339).ok()
}

/// One reply obtained through the authenticated controller. Keep only the
/// device/updater binding and scoped measurements, without supplying routes.
#[derive(Clone, Copy)]
pub(crate) struct Report<'a> {
    pub updater: &'a str,
    reported: OffsetDateTime,
    progress: Option<OffsetDateTime>,
    data: &'a Value,
}

impl<'a> Report<'a> {
    fn download(&self) -> io::Result<Option<(OffsetDateTime, &'a str, u64)>> {
        let row = self.data;
        if ["downloadSha256", "downloadedBytes", "progressUtc"]
            .iter()
            .all(|key| row[*key].is_null())
        {
            return Ok(None);
        }
        let at = self.progress.ok_or(io::ErrorKind::InvalidData)?;
        let hash = text(row, "downloadSha256");
        let bytes = row["downloadedBytes"]
            .as_u64()
            .ok_or(io::ErrorKind::InvalidData)?;
        if !digest_id(hash) || bytes >= 32 * CHUNK || !bytes.is_multiple_of(CHUNK) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some((at, hash, bytes)))
    }
}

pub(crate) type Reports<'a> = HashMap<&'a str, Report<'a>>;

pub(crate) fn parse(reply: &Value) -> io::Result<Reports<'_>> {
    let rows = reply
        .as_array()
        .filter(|r| r.len() <= 128)
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut reports = Reports::new();
    let mut updaters = HashSet::new();
    for data in rows {
        let id = text(data, "fingerprint");
        let updater = text(data, "updater");
        if !digest_id(id)
            || !digest_id(updater)
            || reports.contains_key(id)
            || !updaters.insert(updater)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let reported = stamp(data, "reportedUtc").ok_or(io::ErrorKind::InvalidData)?;
        reports.insert(
            id,
            Report {
                updater,
                reported,
                progress: stamp(data, "progressUtc"),
                data,
            },
        );
    }
    Ok(reports)
}

fn hidden(peer: &Peer) -> bool {
    peer.platform == "windows"
        && peer.online
        && peer.independent_updater
        && peer.hidden_service
        && peer.state == "failed"
        && digest_id(&peer.fingerprint)
        && digest_id(&peer.sha256)
}

/// C# checks the updater only when the local account cannot inspect the service
/// image. A failed query is inconclusive and must not remove peers from the list.
/// Run on the discovery worker. No I/O for a roster with no obscured services.
pub fn confirm_hidden_services(controller: &Controller, peers: &mut [Peer]) -> io::Result<()> {
    if peers.iter().any(hidden) {
        let reply = controller.update_reports()?;
        confirm(peers, &parse(&reply)?);
    }
    Ok(())
}

pub(crate) fn confirm(peers: &mut [Peer], reports: &Reports<'_>) {
    for peer in peers.iter_mut().filter(|p| hidden(p)) {
        let Some(report) = reports.get(peer.fingerprint.as_str()) else {
            continue;
        };
        let data = report.data;
        if matches!(text(data, "state"), "installed" | "ready")
            && text(data, "sha256") == peer.sha256
            && version(&peer.version).is_ok_and(|v| version(text(data, "version")).ok() == Some(v))
        {
            peer.state = "current".into();
        }
    }
}

/// The UI may show a candidate and its progress. It may only replace the
/// installed version when the updater explicitly reports running bytes.
pub(crate) enum Change<'a> {
    State(&'static str, &'static str),
    Transfer(u64),
    Installed {
        state: &'static str,
        number: &'a str,
        hash: &'a str,
    },
}

pub(crate) struct Follow {
    pub updater: String,
    receipt: OffsetDateTime,
    progress: Option<OffsetDateTime>,
    last_activity: Instant,
    installing: bool,
}

impl Follow {
    pub fn new(previous: &Report<'_>, now: Instant) -> Self {
        Self {
            updater: previous.updater.into(),
            receipt: previous.reported,
            progress: previous.progress,
            last_activity: now,
            installing: false,
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_activity) >= SILENCE
    }

    pub fn requested(&mut self, now: Instant) {
        self.last_activity = now;
    }

    /// Return true if a job has a terminal UI result. Lack of a receipt is
    /// never evidence of a failed installation. A changed enrollment cannot
    /// confirm a request sent to the former updater.
    pub fn observe<'a>(
        &mut self,
        release: &Release,
        report: Option<&Report<'a>>,
        now: Instant,
        mut emit: impl FnMut(Change<'a>),
    ) -> bool {
        let Some(r) = report.filter(|r| r.updater == self.updater) else {
            emit(Change::State("pending", ""));
            return true;
        };
        let data = r.data;
        if r.reported > self.receipt {
            self.receipt = r.reported;
            let hash = text(data, "sha256");
            let number = text(data, "version");
            match text(data, "state") {
                "installing" => {
                    self.installing = true;
                    self.last_activity = now;
                    emit(Change::State("restarting", ""));
                }
                "deferred" => {
                    emit(Change::State("busy", ""));
                    return true;
                }
                "failed"
                    if !self.installing
                        && hash == release.hash
                        && version(text(data, "updaterVersion"))
                            .is_ok_and(|v| v >= [1, 1, 1, 0]) =>
                {
                    emit(Change::State("checking", "UpdateRetrying"));
                }
                "installed" | "ready" | "recovered" => {
                    if let Ok(actual) = version(number)
                        && digest_id(hash)
                    {
                        let state = match actual.cmp(&release.number) {
                            Ordering::Greater => "newer",
                            Ordering::Less => "published",
                            Ordering::Equal if hash == release.hash => "current",
                            Ordering::Equal => "conflict",
                        };
                        emit(Change::Installed {
                            state,
                            number,
                            hash,
                        });
                    } else {
                        emit(Change::State("failed", "UpdateIncomplete"));
                    }
                    return true;
                }
                _ => {
                    emit(Change::State("failed", "UpdateIncomplete"));
                    return true;
                }
            }
        }
        // The relay records a chunk only when it receives the next request.
        // The final partial or complete chunk can never prove completion.
        if !self.installing
            && let Some(at) = r.progress
            && Some(at) > self.progress
            && text(data, "downloadSha256") == release.hash
            && let Some(bytes) = data["downloadedBytes"].as_u64()
            && bytes < release.size
            && bytes.is_multiple_of(CHUNK)
        {
            self.progress = Some(at);
            self.last_activity = now;
            emit(Change::Transfer(bytes));
        }
        false
    }
}
