//! Passive progress for updates that started independently of this controller.
use super::{Report, SILENCE, confirm, parse};
use crate::{Outcome, Receipt, Release, local::receipt};
use rd_controller::{Controller, Peer};
use std::io;
use time::{Duration, OffsetDateTime};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceUpdate {
    pub fingerprint: String,
    /// Latest actual receipt. During a download this can be the previous release.
    pub last_report: Receipt,
    pub activity: Option<Activity>,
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
    known: Option<&Release>,
) -> io::Result<Vec<DeviceUpdate>> {
    let reply = controller.update_reports()?;
    let reports = parse(&reply)?;
    let now = OffsetDateTime::now_utc();
    let rows = peers
        .iter()
        .filter(|p| p.platform == "windows")
        .filter_map(|p| reports.get(p.fingerprint.as_str()))
        .map(|report| snapshot(report, known, now))
        .collect::<io::Result<Vec<_>>>()?;
    confirm(peers, &reports);
    Ok(rows)
}

fn snapshot(
    report: &Report<'_>,
    known: Option<&Release>,
    now: OffsetDateTime,
) -> io::Result<DeviceUpdate> {
    let last_report = receipt(report.data, "reportedUtc")?;
    let fresh = |at| {
        let age: Duration = now - at;
        age >= -Duration::minutes(1) && age < SILENCE
    };
    let activity = if let Some((at, hash, bytes)) = report
        .download()?
        .filter(|(at, _, _)| *at >= report.reported)
    {
        let total = known
            .filter(|release| release.hash == hash)
            .map(|release| release.size);
        if !fresh(at) || total.is_some_and(|size| bytes >= size) {
            Some(Activity::Unconfirmed)
        } else {
            Some(Activity::Downloading { at, bytes, total })
        }
    } else if last_report.outcome == Outcome::Installing {
        Some(if fresh(report.reported) {
            Activity::Installing
        } else {
            Activity::Unconfirmed
        })
    } else {
        None
    };
    Ok(DeviceUpdate {
        fingerprint: super::text(report.data, "fingerprint").to_owned(),
        last_report,
        activity,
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
        let mut installing = reported();
        installing[0]["reportedUtc"] = json!("2026-01-02T03:05:06Z");
        installing[0]["state"] = json!("installing");
        let s = parse(&installing).unwrap();
        let next = snapshot(s.values().next().unwrap(), Some(&release), now).unwrap();
        assert_eq!(next.activity, Some(Activity::Installing));
    }
}
