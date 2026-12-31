//! Run read-only UI inspection out of process. A stalled provider
//! cannot block the receiver, and no UIA object crosses the helper boundary.
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::Command,
    ptr::null,
};
use tempfile::{NamedTempFile, TempPath};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
    System::{
        JobObjects::*,
        Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
    },
};

mod automation;
const MAX_JOB: usize = 8 * 1024 * 1024;

fn read(path: &Path) -> io::Result<Value> {
    let mut sealed = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?
        .take(MAX_JOB as u64 + 1)
        .read_to_end(&mut sealed)?;
    if sealed.is_empty() || sealed.len() > MAX_JOB {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let bytes = rd_controller::protect_data(&sealed, &[], false, false)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn write(file: &mut NamedTempFile, value: &Value) -> io::Result<()> {
    let plain = zeroize::Zeroizing::new(serde_json::to_vec(value)?);
    let sealed = rd_controller::protect_data(&plain, &[], true, false)?;
    file.write_all(&sealed)
}

fn reply(result: io::Result<Value>) -> Value {
    match result {
        Ok(data) => json!({"id":"ui","ok":true,"data":data}),
        Err(e) => {
            json!({"id":"ui","ok":false,"data":null,"error":"ui_automation_failed","message":e.to_string()})
        }
    }
}

fn launch(request: &Value, current: &dyn Fn() -> bool) -> io::Result<Value> {
    let root = request["root"]
        .as_str()
        .ok_or(io::ErrorKind::InvalidInput)?;
    let dir = std::path::absolute(root)?.join("ui-jobs");
    fs::create_dir_all(&dir)?;
    let expires = (OffsetDateTime::now_utc() + time::Duration::minutes(5))
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    let mut file = tempfile::Builder::new()
        .prefix("")
        .rand_bytes(32)
        .tempfile_in(&dir)?;
    write(
        &mut file,
        &json!({"operation":request["operation"],"args":request["args"],"expires":expires}),
    )?;
    let path = file.into_temp_path();
    let result = TempPath::try_from_path(path.with_extension("result"))?;
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    // Cancel the helper and its descendants together, as Process.Kill(true)
    // did. Never terminate unrelated instances or children on normal exit.
    let handle = unsafe { CreateJobObjectW(null(), null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let group = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--ui-job")
        .arg(&path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    if unsafe { AssignProcessToJobObject(group.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let e = io::Error::last_os_error();
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    loop {
        let wait = unsafe { WaitForSingleObject(child.as_raw_handle(), 50) };
        if wait == WAIT_OBJECT_0 {
            break;
        }
        if wait != WAIT_TIMEOUT || !current() {
            if unsafe { TerminateJobObject(group.as_raw_handle(), 1) } == 0 {
                let _ = child.kill();
            }
            child.wait()?;
            return Err(io::ErrorKind::Interrupted.into());
        }
    }
    let status = child.wait()?;
    let answer = read(&result)?;
    if answer["id"] != "ui" || answer["ok"] != status.success() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(answer)
}

/// Keep UI automation providers inside the existing cancellable helper.
pub(crate) fn inspect(root: &Path, args: &Value, current: &dyn Fn() -> bool) -> io::Result<Value> {
    if !root.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let wait = automation::Args::parse(args)?.wait_ms;
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(10000 + u64::from(wait));
    let request = json!({"root":root,"operation":"ui.inspect","args":args});
    if serde_json::to_vec(&request)?.len() > MAX_JOB {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut answer = launch(&request, &|| {
        current() && std::time::Instant::now() < deadline
    })?;
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if answer["ok"] != true {
        return Err(io::Error::other(
            answer["message"]
                .as_str()
                .unwrap_or("UI automation failed.")
                .to_owned(),
        ));
    }
    Ok(answer["data"].take())
}

fn validate(job: &Value, now: OffsetDateTime) -> io::Result<()> {
    let expires = job["expires"]
        .as_str()
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok());
    if !expires.is_some_and(|t| t >= now && t <= now + time::Duration::minutes(6)) {
        return Err(io::Error::other("Expired UI job."));
    }
    match job["operation"].as_str() {
        Some("ui.inspect") => Ok(()),
        _ => Err(io::Error::other("Unsupported UI job.")),
    }
}

pub(super) fn execute(path: &str) -> io::Result<i32> {
    let path = Path::new(path);
    let dir = path
        .parent()
        .filter(|d| d.ends_with("ui-jobs"))
        .ok_or(io::ErrorKind::InvalidInput)?;
    if !path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let job = read(path)?;
    let outcome =
        validate(&job, OffsetDateTime::now_utc()).and_then(|()| automation::run(&job["args"]));
    let code = i32::from(outcome.is_err());
    let mut result = NamedTempFile::new_in(dir)?;
    write(&mut result, &reply(outcome))?;
    result.persist_noclobber(path.with_extension("result"))?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_fresh_inspection_jobs_can_reach_automation() {
        let now = OffsetDateTime::UNIX_EPOCH;
        for (op, seconds, allowed) in [
            ("ui.inspect", 300, true),
            ("ui.inspect", 360, true),
            ("ui.click", 60, false),
            ("ui.inspect", -1, false),
            ("ui.inspect", 361, false),
            ("ui.text", 300, false),
        ] {
            let time = (now + time::Duration::seconds(seconds))
                .format(&Rfc3339)
                .unwrap();
            assert_eq!(
                validate(&json!({"operation":op,"expires": time}), now).is_ok(),
                allowed
            );
        }
        assert!(execute("arbitrary-path").is_err());
    }

    #[test]
    fn expired_protected_request_returns_an_encrypted_failure_without_accessing_uia() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("ui-jobs");
        fs::create_dir(&dir).unwrap();
        let mut file = tempfile::Builder::new()
            .prefix("")
            .rand_bytes(32)
            .tempfile_in(&dir)
            .unwrap();
        write(
            &mut file,
            &json!({"operation":"ui.inspect","args":{"pid":0},"expires":"1970-01-01T00:00:00Z"}),
        )
        .unwrap();
        let path = file.into_temp_path();
        assert_eq!(execute(path.to_str().unwrap()).unwrap(), 1);
        let answer = read(&path.with_extension("result")).unwrap();
        assert_eq!(answer["error"], "ui_automation_failed");
        assert_eq!(answer["message"], "Expired UI job.");
    }
}
