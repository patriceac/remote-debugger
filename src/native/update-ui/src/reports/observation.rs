//! Passive progress for updates that started independently of this controller.
use super::{Report, SILENCE, confirm, parse};
use crate::{Outcome, Receipt, Release, Timings, local::receipt};
use rd_controller::{Controller, Peer};
use rd_update_job::{Product, digest_id, pin_file};
use std::{io, path::PathBuf, sync::Mutex};
use time::{Duration, OffsetDateTime};

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceUpdate {
    pub fingerprint: String,
    pub updater: String,
    /// Latest actual receipt. During a download this can be the previous release.
    pub last_report: Receipt,
    pub activity: Option<Activity>,
    pub timings: Timings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Downloading {
        at: OffsetDateTime,
        bytes: u64,
        /// Available only when a verified release matches the download digest.
        total: Option<u64>,
    },
    Installing,
    /// A transfer or installation stopped reporting. Never infer failure.
    Unconfirmed,
}

impl Activity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Downloading { .. } => "ConnectionTransferring",
            Self::Installing => "TransferRestarting",
            Self::Unconfirmed => "ConnectionConfirmationPending",
        }
    }

    pub fn percent(self) -> Option<u8> {
        match self {
            Self::Downloading {
                bytes,
                total: Some(total),
                ..
            } if bytes < total => Some((100 * bytes as u128 / total as u128) as u8),
            _ => None,
        }
    }
}

/// On a desktop worker, use this instead of confirm_hidden_services when the
/// update details are visible. One read for the whole approved roster. Never
/// overwrite a peer's version, connection state or service privileges for
/// a download or a candidate. The existing active session label takes priority.
pub fn observe_updates(
    controller: &Controller,
    peers: &mut [Peer],
    product: impl FnOnce() -> io::Result<PathBuf>,
    publisher: Option<&str>,
) -> io::Result<Vec<DeviceUpdate>> {
    let reply = controller.update_reports()?;
    let reports = parse(&reply)?;
    let now = OffsetDateTime::now_utc();
    let approved: Vec<_> = peers
        .iter()
        .filter(|p| p.platform == "windows")
        .filter_map(|p| reports.get(p.fingerprint.as_str()))
        .collect();
    let known = matching_download(&approved, now, product, publisher);
    let mut rows = approved
        .into_iter()
        .map(|report| snapshot(report, known.as_ref(), now))
        .collect::<io::Result<Vec<_>>>()?;
    let active: Vec<_> = rows
        .iter()
        .filter(|row| {
            matches!(
                row.activity,
                Some(Activity::Downloading { .. } | Activity::Installing)
            )
        })
        .map(|row| row.fingerprint.as_str())
        .collect();
    if !active.is_empty()
        && let Ok(mut history) = controller.update_timings(&active)
    {
        for row in &mut rows {
            if let Some(timings) = history.remove(&row.fingerprint) {
                row.timings = timings;
            }
        }
    }
    confirm(peers, &reports);
    Ok(rows)
}

fn fresh(now: OffsetDateTime, at: OffsetDateTime) -> bool {
    let age = now - at;
    age >= -Duration::minutes(1) && age < SILENCE
}

// The signed Windows host is the distributable image, never Desktop.exe.
// Check the small public manifest first. A 0.12.6 feed or a different 0.12.7
// build must not inherit the trial's length, even when version strings match.
fn matching_download(
    approved: &[&Report<'_>],
    now: OffsetDateTime,
    product: impl FnOnce() -> io::Result<PathBuf>,
    publisher: Option<&str>,
) -> Option<Release> {
    let publisher = publisher.filter(|pin| digest_id(pin))?;
    let mut downloads = approved
        .iter()
        .filter_map(|report| {
            let (at, hash, _) = report.download().ok()??;
            (at >= report.reported && fresh(now, at)).then_some(hash)
        })
        .peekable();
    downloads.peek()?;
    let root = product().ok()?;
    let manifest = pin_file(&root.join("build-info.json")).ok()?;
    if !(1..=65536).contains(&manifest.metadata().ok()?.len()) {
        return None;
    }
    let info: serde_json::Value = serde_json::from_reader(manifest).ok()?;
    let hash = info["executableSha256"].as_str()?;
    let version = env!("CARGO_PKG_VERSION");
    if info["localTrial"] != crate::LOCAL_TRIAL
        || info["version"] != version
        || !downloads.any(|h| h == hash)
    {
        return None;
    }
    // Keep only the verified digest and size in memory. Never hold an image
    // between refreshes or use the cache as an installation/authorization check.
    static VERIFIED: Mutex<Option<(String, Release)>> = Mutex::new(None);
    let mut saved = VERIFIED.lock().ok()?;
    if let Some((pin, release)) = saved.as_ref()
        && publisher == pin
        && release.hash == hash
    {
        return Some(release.clone());
    }
    let path = root.join("RemoteDebugger.exe");
    let held = pin_file(&path).ok()?;
    let image = Product::verify(&path, version, hash, publisher).ok()?;
    if crate::LOCAL_TRIAL && !image.standby {
        return None;
    }
    let known = Release::new(&image.version, hash, held.metadata().ok()?.len()).ok()?;
    *saved = Some((publisher.into(), known.clone()));
    Some(known)
}

fn snapshot(
    report: &Report<'_>,
    known: Option<&Release>,
    now: OffsetDateTime,
) -> io::Result<DeviceUpdate> {
    let last_report = receipt(report.data, "reportedUtc")?;
    let activity = if let Some((at, hash, bytes)) = report
        .download()?
        .filter(|(at, _, _)| *at >= report.reported)
    {
        let total = known
            .filter(|release| release.hash == hash)
            .map(|release| release.size);
        if !fresh(now, at) || total.is_some_and(|size| bytes >= size) {
            Some(Activity::Unconfirmed)
        } else {
            Some(Activity::Downloading { at, bytes, total })
        }
    } else if last_report.outcome == Outcome::Installing {
        Some(if fresh(now, report.reported) {
            Activity::Installing
        } else {
            Activity::Unconfirmed
        })
    } else {
        None
    };
    Ok(DeviceUpdate {
        fingerprint: super::text(report.data, "fingerprint").to_owned(),
        updater: report.updater.to_owned(),
        last_report,
        activity,
        timings: Timings::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::{CHUNK, status_envelope};
    use serde_json::{Value, json};

    fn reported() -> Value {
        json!([{
            "fingerprint":"A".repeat(64),"updater":"B".repeat(64),
            "version":"0.12.6","updaterVersion":"1.2.0","sha256":"C".repeat(64),
            "reportedUtc":"2026-01-02T03:04:05.001Z","state":"ready",
            "downloadSha256":"D".repeat(64),"downloadedBytes":3*CHUNK,
            "progressUtc":"2026-01-02T03:05:04.010Z"
        }])
    }

    #[test]
    fn read_only_status_preserves_cli_shape_and_rejects_bad_bindings_and_offsets() {
        let mut reply = reported();
        reply[0]["extra"] = json!("unsupported");
        assert_eq!(
            status_envelope(reply.clone()).unwrap(),
            json!({"ok":true,"devices":reported()})
        );
        assert!(status_envelope(json!([reply[0], reply[0]])).is_err());
        for v in [json!(-1), json!(32 * CHUNK), json!(CHUNK + 1)] {
            reply[0]["downloadedBytes"] = v;
            assert!(status_envelope(reply.clone()).is_err());
        }
    }

    #[test]
    fn ongoing_downloads_need_an_exact_size_and_stale_activity_never_claims_failure() {
        let reply = reported();
        let reports = parse(&reply).unwrap();
        let row = reports.values().next().unwrap();
        let now = row.progress.unwrap() + Duration::seconds(3);
        let release = Release::new("0.12.7", &"D".repeat(64), 8 * CHUNK).unwrap();
        let current = snapshot(row, Some(&release), now).unwrap();
        assert_eq!(current.last_report.image.version, "0.12.6");
        assert_eq!(current.activity.unwrap().percent(), Some(37));
        assert_eq!(
            snapshot(row, None, now)
                .unwrap()
                .activity
                .unwrap()
                .percent(),
            None
        );
        let other = Release::new("0.12.7", &"E".repeat(64), 8 * CHUNK).unwrap();
        assert_eq!(
            snapshot(row, Some(&other), now)
                .unwrap()
                .activity
                .unwrap()
                .percent(),
            None
        );
        let stale = snapshot(row, Some(&release), now + Duration::minutes(31)).unwrap();
        assert_eq!(stale.activity, Some(Activity::Unconfirmed));
        let never = || panic!("stale or idle telemetry must not access the installation");
        let pin = "A".repeat(64);
        assert!(
            matching_download(&[row], now + Duration::minutes(31), never, Some(&pin)).is_none()
        );
        let mut installing = reported();
        installing[0]["reportedUtc"] = json!("2026-01-02T03:05:06Z");
        installing[0]["state"] = json!("installing");
        let s = parse(&installing).unwrap();
        let next = snapshot(s.values().next().unwrap(), Some(&release), now).unwrap();
        assert_eq!(next.activity, Some(Activity::Installing));
        assert!(matching_download(&[s.values().next().unwrap()], now, never, Some(&pin)).is_none());
    }

    #[test]
    #[ignore = "requires a signed local artifact, never reads the installation"]
    fn signed_stage_size_needs_the_exact_host_bytes_and_publisher() {
        let root = std::path::PathBuf::from(
            std::env::var_os("RD_TEST_TRIAL_STAGE")
                .expect("Set RD_TEST_TRIAL_STAGE to the signed stage"),
        )
        .join(r"guarded\release");
        let host = root.join("RemoteDebugger.exe");
        let hash = rd_update_job::digest(pin_file(&host).unwrap()).unwrap();
        let publisher =
            rd_update_job::digest(pin_file(&root.join("RemoteDebugger.publisher.cer")).unwrap())
                .unwrap();
        let mut reply = reported();
        reply[0]["version"] = json!(env!("CARGO_PKG_VERSION"));
        let find = |reply: &Value, pin: &str| {
            let reports = parse(reply).unwrap();
            let row = reports.values().next().unwrap();
            matching_download(
                &[row],
                row.progress.unwrap(),
                || Ok(root.clone()),
                Some(pin),
            )
        };
        assert!(find(&reply, &publisher).is_none());
        reply[0]["downloadSha256"] = json!(hash);
        let exact = find(&reply, &publisher).unwrap();
        assert_eq!(exact.size, std::fs::metadata(host).unwrap().len());
        assert!(find(&reply, &"1".repeat(64)).is_none());
        reply[0]["downloadSha256"] = json!("2".repeat(64));
        assert!(find(&reply, &publisher).is_none());
    }
}
