//! Read-only updater status for the installed desktop. These are historical
//! observations, not proof of authorization or of a running Windows service.
use rd_update_job::{digest_id, version};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub version: String,
    pub sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ready,
    Installing,
    Installed,
    Recovered,
    Failed,
    Deferred,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub at: OffsetDateTime,
    pub outcome: Outcome,
    /// The reported image. For installing or failed this can be a candidate.
    pub image: Image,
    pub updater_version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateError {
    pub at: OffsetDateTime,
    pub kind: String,
    pub code: Option<i32>,
    pub hresult: Option<i32>,
}

/// A due check still respects the scheduler's startup delay, retries and sleep.
/// A manual check does not move a saved future deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    AwaitingEnrollment,
    Due(Option<OffsetDateTime>),
    Scheduled(OffsetDateTime),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalStatus {
    pub schedule: Schedule,
    pub last_report: Option<Receipt>,
    pub last_error: Option<UpdateError>,
    /// An outstanding local transaction can be recovering after a restart.
    /// Its presence does not imply a running download or a successful install.
    pub pending: Option<Image>,
    pub last_install: Option<Image>,
    pub last_failure: Option<Image>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn date(value: &Value) -> io::Result<OffsetDateTime> {
    OffsetDateTime::parse(value.as_str().ok_or_else(invalid)?, &Rfc3339).map_err(|_| invalid())
}

fn number(value: &Value) -> io::Result<String> {
    let n = value.as_str().ok_or_else(invalid)?;
    version(n)?;
    Ok(n.to_owned())
}

fn image(row: &Value) -> io::Result<Image> {
    let hash = row["sha256"]
        .as_str()
        .filter(|v| digest_id(v))
        .ok_or_else(invalid)?;
    Ok(Image {
        version: number(&row["version"])?,
        sha256: hash.into(),
    })
}

pub(crate) fn receipt(row: &Value, at: &str) -> io::Result<Receipt> {
    let outcome = match row["state"].as_str() {
        Some("ready") => Outcome::Ready,
        Some("installing") => Outcome::Installing,
        Some("installed") => Outcome::Installed,
        Some("recovered") => Outcome::Recovered,
        Some("failed") => Outcome::Failed,
        Some("deferred") => Outcome::Deferred,
        _ => return Err(invalid()),
    };
    Ok(Receipt {
        at: date(&row[at])?,
        outcome,
        image: image(row)?,
        updater_version: number(&row["updaterVersion"])?,
    })
}

fn failure(row: &Value) -> io::Result<UpdateError> {
    let kind = row["error"]
        .as_str()
        .filter(|name| {
            (1..=96).contains(&name.len())
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.')
        })
        .ok_or_else(invalid)?;
    let code = |key: &str| row[key].as_i64().and_then(|v| v.try_into().ok());
    Ok(UpdateError {
        at: date(&row["at"])?,
        kind: kind.into(),
        code: code("code"),
        hresult: code("hResult"),
    })
}

fn schedule(raw: Option<&[u8]>, now: OffsetDateTime) -> Schedule {
    let Some(at) = raw
        .and_then(|s| serde_json::from_slice::<Value>(s).ok())
        .and_then(|v| date(&v).ok())
        .filter(|at| *at <= now + Duration::hours(12))
    else {
        return Schedule::Due(None);
    };
    if at > now {
        Schedule::Scheduled(at)
    } else {
        Schedule::Due(Some(at))
    }
}

/// Read the public markers below the product's Windows known-folder path.
/// Supply installed::product(), never a peer-provided path. No access to
/// Private, credential material, services, processes, the relay or the network.
pub fn local_status(product: &Path) -> io::Result<LocalStatus> {
    local_at(product, OffsetDateTime::now_utc())
}

fn local_at(product: &Path, now: OffsetDateTime) -> io::Result<LocalStatus> {
    const REPARSE_POINT: u32 = 0x400; // FILE_ATTRIBUTE_REPARSE_POINT
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000; // FILE_FLAG_OPEN_REPARSE_POINT
    let dir = product.join("Updater");
    for path in [product, dir.as_path()] {
        let m = fs::symlink_metadata(path)?;
        if !m.is_dir() || m.file_attributes() & REPARSE_POINT != 0 {
            return Err(invalid());
        }
    }
    // Preserve Windows' default delete sharing so a read cannot block the
    // scheduler's atomic receipt replacement. Bound both the file and read.
    let read = |name: &str, max: u64| -> io::Result<Option<Vec<u8>>> {
        let f = match File::options()
            .read(true)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(dir.join(name))
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let m = f.metadata()?;
        if !m.is_file() || m.file_attributes() & REPARSE_POINT != 0 || m.len() > max {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        f.take(max + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(invalid());
        }
        Ok(Some(bytes))
    };
    let json = |name: &str| -> io::Result<Option<Value>> {
        read(name, 8192)?
            .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| invalid()))
            .transpose()
    };
    let identity = read("identity.txt", 64)?;
    let enrolled = identity
        .as_deref()
        .is_some_and(|s| std::str::from_utf8(s).is_ok_and(digest_id))
        && read("enrolled.txt", 64)? == identity;
    let deadline = if enrolled {
        match read("next-check.json", 512) {
            Ok(raw) => schedule(raw.as_deref(), now),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => Schedule::Due(None),
            Err(e) => return Err(e),
        }
    } else {
        Schedule::AwaitingEnrollment
    };
    let last_report = json("ready.json")?
        .as_ref()
        .map(|v| receipt(v, "at"))
        .transpose()?;
    let last_error = json("error.json")?.as_ref().map(failure).transpose()?;
    let decision = |name| json(name)?.as_ref().map(image).transpose();
    Ok(LocalStatus {
        schedule: deadline,
        last_report,
        last_error,
        pending: decision("applying.json")?,
        last_install: decision("installed.json")?,
        last_failure: decision("failed.json")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn public_snapshot_distinguishes_a_manual_receipt_from_the_automatic_timer() {
        let path = std::env::temp_dir().join(format!(
            "rd-status-{}-{}",
            std::process::id(),
            OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        let dir = path.join("Updater");
        fs::create_dir(&path).unwrap();
        fs::create_dir(&dir).unwrap();
        let now = date(&json!("2026-01-02T03:04:05Z")).unwrap();
        let write = |name: &str, body: &str| fs::write(dir.join(name), body).unwrap();
        write("identity.txt", &"0".repeat(64));
        write("enrolled.txt", &"1".repeat(64));
        assert_eq!(
            local_at(&path, now).unwrap().schedule,
            Schedule::AwaitingEnrollment
        );
        write("enrolled.txt", &"0".repeat(64));
        write("next-check.json", r#""2026-01-02T07:04:05+01:00""#);
        let release = json!({"at":"2026-01-02T03:04:05Z","version":"0.12.6","sha256":"A".repeat(64),"state":"ready","updaterVersion":"1.2.0"});
        write("ready.json", &release.to_string());
        write("installed.json", &release.to_string());
        write(
            "applying.json",
            &json!({"version":"0.12.7","sha256":"B".repeat(64)}).to_string(),
        );
        write(
            "error.json",
            r#"{"at":"2026-01-02T03:04:07Z","error":"HttpRequestException","code":503,"hResult":null}"#,
        );
        let status = local_at(&path, now).unwrap();
        let due = now + Duration::hours(3);
        assert_eq!(status.schedule, Schedule::Scheduled(due));
        assert_eq!(
            status.last_install.unwrap(),
            status.last_report.unwrap().image
        );
        assert_eq!(status.last_error.unwrap().code, Some(503));
        assert_eq!(status.pending.unwrap().version, "0.12.7");
        assert_eq!(
            local_at(&path, due).unwrap().schedule,
            Schedule::Due(Some(due))
        );
        for value in [r#""2099-01-01T00:00:00Z""#, "bad", &"a".repeat(513)] {
            write("next-check.json", value);
            assert_eq!(local_at(&path, now).unwrap().schedule, Schedule::Due(None));
        }
        write("ready.json", "{}");
        assert!(local_at(&path, now).is_err());
        for name in [
            "ready.json",
            "identity.txt",
            "enrolled.txt",
            "next-check.json",
            "applying.json",
            "installed.json",
            "error.json",
        ] {
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::remove_dir(dir).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
