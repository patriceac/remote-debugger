//! Existing installations can retain a pending interactive update. Never
//! overwrite its files while a live owner or a support session can use them.
use crate::{
    ExecutableSnapshot, checked,
    journal::guid,
    require,
    storage::{self, Paths},
};
use serde_json::Value;
use std::{
    fs, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
};
use time::{Duration, OffsetDateTime};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        System::Threading::*,
    },
    core::w,
};

pub fn active(paths: &Paths) -> io::Result<bool> {
    if paths.install.join("removing").try_exists()? {
        return Ok(true);
    }
    unsafe {
        let handle = OpenEventW(
            SYNCHRONIZATION_SYNCHRONIZE,
            0,
            w!("Global\\RemoteDebugger.ActiveSupport"),
        );
        if handle.is_null() {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                Ok(false)
            } else {
                Err(e)
            };
        }
        let event = OwnedHandle::from_raw_handle(handle);
        match WaitForSingleObject(event.as_raw_handle(), 0) {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

pub fn process_start(pid: u32) -> io::Result<Option<i64>> {
    require(pid > 0)?;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let process = OwnedHandle::from_raw_handle(handle);
        let mut start = FILETIME::default();
        checked(GetProcessTimes(
            process.as_raw_handle(),
            &mut start,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        ))?;
        let file_ticks = ((start.dwHighDateTime as i64) << 32) | start.dwLowDateTime as i64;
        Ok(Some(file_ticks + 504_911_232_000_000_000))
    }
}

fn alive(record: &Value, id: &str, start: &str) -> io::Result<bool> {
    let pid = record[id]
        .as_u64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or(io::ErrorKind::InvalidData)?;
    require(pid > 0)?;
    if let Some(actual) = process_start(pid as u32)? {
        let ticks = record[start].as_i64().ok_or(io::ErrorKind::InvalidData)?;
        return Ok(ticks <= 0 || ticks == actual);
    }
    Ok(false)
}

fn state(record: &Value) -> Option<usize> {
    const NAMES: [&str; 10] = [
        "Receiving",
        "Staged",
        "Armed",
        "Replacing",
        "AwaitingStartupHealth",
        "RunningPendingRemoteHealth",
        "Completed",
        "RolledBack",
        "Cancelled",
        "Failed",
    ];
    let v = &record["state"];
    let n = if let Some(s) = v.as_str() {
        NAMES
            .iter()
            .position(|name| name == &s)
            .or_else(|| s.parse().ok())?
    } else {
        v.as_u64()? as usize
    };
    (n < NAMES.len()).then_some(n)
}

fn date(record: &Value, key: &str) -> io::Result<OffsetDateTime> {
    let raw = record[key].as_str().ok_or(io::ErrorKind::InvalidData)?;
    let value = OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
        .map_err(|_| io::ErrorKind::InvalidData)?;
    require(value.year() > 1)?;
    Ok(value)
}

fn modified(path: &Path) -> io::Result<OffsetDateTime> {
    Ok(fs::symlink_metadata(path)?.modified()?.into())
}

fn records(paths: &Paths) -> io::Result<Vec<PathBuf>> {
    let dir = paths.transactions();
    storage::safe(&dir)?;
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    let mut list = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("json"))
        {
            storage::safe(&path)?;
            if item.file_type()?.is_file() {
                list.push(path);
            }
        }
    }
    Ok(list)
}

fn candidate(path: &Path, record: &Value) -> io::Result<ExecutableSnapshot> {
    let id = record["transactionId"]
        .as_str()
        .ok_or(io::ErrorKind::InvalidData)?;
    require(guid(id) && path.file_stem().is_some_and(|v| v.eq_ignore_ascii_case(id)))?;
    let raw = &record["candidate"];
    let item = ExecutableSnapshot::parse(raw)?;
    // The local journal requires canonical digests even when a peer snapshot
    // would allow an equivalent mixed-case value.
    require(raw["sha256"] == item.sha256 && raw["signerThumbprint"] == item.signer_thumbprint)?;
    item.release()?;
    Ok(item)
}

fn superseded(
    paths: &Paths,
    path: &Path,
    record: &Value,
    retire: bool,
    now: OffsetDateTime,
) -> io::Result<bool> {
    if date(record, "reconnectExpiresUtc")? > now {
        return Ok(false);
    }
    let old = candidate(path, record)?;
    let time = date(record, "updatedUtc")?;
    let app = crate::pin_file(paths.app())?;
    let digest = crate::digest(&app)?;
    if old.sha256 == digest {
        return Ok(false);
    }
    for other in records(paths)? {
        let proof: Value = storage::json(&other)?;
        if state(&proof) != Some(6) || date(&proof, "updatedUtc")? <= time {
            continue;
        }
        let next = candidate(&other, &proof)?;
        if next.sha256 != digest || next.size != app.metadata()?.len() {
            continue;
        }
        require(
            next.signer_thumbprint == old.signer_thumbprint && next.release()? > old.release()?,
        )?;
        if retire {
            let target = storage::suffix(path, ".superseded");
            storage::safe(&target)?;
            require(!target.try_exists()?)?;
            fs::rename(path, target)?;
        }
        return Ok(true);
    }
    Ok(false)
}

fn busy_record(paths: &Paths, path: &Path, retire: bool, now: OffsetDateTime) -> io::Result<bool> {
    let record = storage::json::<Value>(path);
    let parsed = record.and_then(|r| match state(&r) {
        Some(6..=9) => Ok(false),
        Some(5) => Ok(!superseded(paths, path, &r, retire, now).unwrap_or(false)),
        Some(1) => alive(&r, "clientProcessId", "clientStartTicks"),
        Some(_) => Ok(true),
        None => Err(io::ErrorKind::InvalidData.into()),
    });
    // Broken records veto a normal update for a full legacy update window.
    match parsed {
        Ok(v) => Ok(v),
        Err(_) => Ok(modified(path)? >= now - Duration::minutes(20)),
    }
}

pub fn busy(paths: &Paths, retire: bool) -> io::Result<bool> {
    if active(paths)? || paths.support.join("pending-update.json").try_exists()? {
        return Ok(true);
    }
    let now = OffsetDateTime::now_utc();
    for path in records(paths)? {
        if busy_record(paths, &path, retire, now)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Interactive setup cannot trust an unreadable or incomplete record. A
/// staged payload has not begun replacement. A stale health wait can only
/// be retired under the machine lock with proof of a later committed image.
pub fn require_installer_idle(paths: &Paths) -> io::Result<()> {
    require(!paths.support.join("pending-update.json").try_exists()?)?;
    require_refresh_idle(paths, true)
}

/// The service refresh inside an authenticated installer transaction has
/// its own pending marker. It may not retire any other transaction.
pub fn require_refresh_idle(paths: &Paths, retire: bool) -> io::Result<()> {
    require(!paths.install.join("applying.json").try_exists()? && !active(paths)?)?;
    let now = OffsetDateTime::now_utc();
    for path in records(paths)? {
        let record = storage::json::<Value>(&path)?;
        match state(&record) {
            Some(1 | 6..=9) => (),
            Some(5) if retire && superseded(paths, &path, &record, true, now)? => (),
            _ => return Err(io::ErrorKind::WouldBlock.into()),
        }
    }
    Ok(())
}

fn expired(path: &Path, pin: &str, now: OffsetDateTime) -> io::Result<bool> {
    let cutoff = now - Duration::minutes(20);
    if modified(path)? > cutoff {
        return Ok(false);
    }
    let r: Value = storage::json(path)?;
    if path.file_name().is_some_and(|v| v == "pending-update.json") {
        return Ok(r["publisher"] == pin
            && date(&r, "deadline")? < cutoff
            && !alive(&r, "owner", "ownerStart")?);
    }
    let id = r["transactionId"]
        .as_str()
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(guid(id)
        && path.file_stem().is_some_and(|s| s == id)
        && r["candidate"]["signerThumbprint"] == pin
        && date(&r, "reconnectExpiresUtc")? < cutoff
        && date(&r, "updatedUtc")? < cutoff
        && matches!(state(&r), Some(2..=5))
        && !alive(&r, "clientProcessId", "clientStartTicks")?
        && (r["newProcessId"].is_null() || !alive(&r, "newProcessId", "newProcessStartTicks")?))
}

/// Called only by an authorized forward repair under the exclusive installation lock.
pub fn prepare_repair(paths: &Paths, pin: &str) -> io::Result<bool> {
    if active(paths)? {
        return Ok(false);
    }
    let marker = paths.support.join("pending-update.json");
    let now = OffsetDateTime::now_utc();
    let mut stale = Vec::new();
    if marker.try_exists()? {
        stale.push(marker);
    }
    for path in records(paths)? {
        if busy_record(paths, &path, false, now)? {
            stale.push(path);
        }
    }
    if stale
        .iter()
        .any(|path| !expired(path, pin, now).unwrap_or(false))
        || active(paths)?
    {
        return Ok(false);
    }
    for path in stale {
        storage::replace(&path, &storage::suffix(&path, ".superseded"))?;
    }
    Ok(!busy(paths, true)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_a_dead_owner_and_matching_expired_guard_can_be_retired() {
        let fixture = storage::Fixture::new();
        let marker = fixture.paths.support.join("pending-update.json");
        let pid = std::process::id();
        let start = process_start(pid).unwrap().unwrap();
        let pin = "A".repeat(64);
        let now = OffsetDateTime::now_utc();
        for (ticks, allowed) in [(start, false), (start - 1, true)] {
            storage::write(&marker,&json!({"owner":pid,"ownerStart":ticks,"deadline":"2025-01-01T00:00:00Z","publisher":pin})).unwrap();
            assert!(!expired(&marker, &pin, now).unwrap());
            assert!(!expired(&marker, "wrong", now + Duration::hours(2)).unwrap());
            assert_eq!(
                expired(&marker, &pin, now + Duration::hours(2)).unwrap(),
                allowed
            );
        }
    }
    #[test]
    fn a_confirmed_later_release_is_needed_to_retire_an_old_health_wait() {
        let fixture = storage::Fixture::new();
        let paths = &fixture.paths;
        fs::create_dir(paths.transactions()).unwrap();
        storage::save(paths.app(), b"new").unwrap();
        let now = OffsetDateTime::now_utc();
        let record = |id: String, phase: u8, stamp: &str, hash: String, version: &str| {
            let path = paths.transactions().join(format!("{id}.json"));
            storage::write(&path,&json!({"transactionId":id,"updatedUtc":stamp,"reconnectExpiresUtc":stamp,"state":phase,
                "candidate":{"path":paths.app(),"fileVersion":version,"size":3,"sha256":hash,"signerThumbprint":"E".repeat(64)}})).unwrap();
            path
        };
        let old = record(
            "a".repeat(32),
            5,
            "2025-01-01T00:00:00Z",
            "F".repeat(64),
            "0.10.1.0",
        );
        assert!(busy_record(paths, &old, true, now).unwrap());
        let next = record(
            "c".repeat(32),
            6,
            "2025-01-02T00:00:00Z",
            storage::hash(paths.app()).unwrap(),
            "0.10.2.0",
        );
        let proof: Value = storage::json(&next).unwrap();
        for field in ["sha256", "signerThumbprint"] {
            let mut changed = proof.clone();
            changed["candidate"][field] = "e".repeat(64).into();
            assert!(candidate(&next, &changed).is_err());
        }
        assert!(!busy_record(paths, &old, false, now).unwrap());
        assert!(old.exists());
        assert!(!busy_record(paths, &old, true, now).unwrap());
        assert!(!old.exists() && next.exists() && storage::suffix(&old, ".superseded").exists());
    }
}
