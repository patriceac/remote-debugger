use crate::{Control, Install, MINUTE};
use rd_device_proof::Identity;
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    io,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::{Win32::Networking::WinHttp::*, core::w};

const LIMIT: usize = 8192;
const ERROR: &str = "maintenance-error.json";

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// Two fixed endpoints. Keep Windows TLS validation, never forward proofs
// through a redirect, and never authenticate with the service account.
fn request(identity: &Identity, presence: Option<&[u8]>, control: &Control) -> io::Result<Vec<u8>> {
    let (method, path, expected) = match presence {
        Some(_) => ("POST", "/v1/windows/jobs/presence", 204),
        None => ("GET", "/v1/windows/jobs/poll", 200),
    };
    let body = presence.unwrap_or_default();
    let mut headers = String::new();
    for (name, value) in identity.headers(method, path, body, None)? {
        headers.push_str(&format!("{name}: {value}\r\n"));
    }
    if presence.is_some() {
        headers.push_str("Content-Type: application/json\r\n");
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    // Synchronous WinHTTP consumes all input buffers in this scope. Handles
    // are dropped request -> connection -> session, including on failure.
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("RemoteDebuggerUpdater"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        checked(WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 10000))?;
        let connection = Handle::new(WinHttpConnect(
            session.0,
            w!("remote-debugger-relay.pmelekian.workers.dev"),
            443,
            0,
        ))?;
        let req = Handle::new(WinHttpOpenRequest(
            connection.0,
            wide(method).as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let disabled =
            WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS;
        checked(WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_DISABLE_FEATURE,
            (&raw const disabled).cast(),
            4,
        ))?;
        let len = body.len() as u32;
        let payload = if len == 0 {
            null()
        } else {
            body.as_ptr().cast()
        };
        checked(WinHttpSendRequest(
            req.0,
            wide(&headers).as_ptr(),
            u32::MAX,
            payload,
            len,
            len,
            0,
        ))?;
        checked(WinHttpReceiveResponse(req.0, null_mut()))?;
        let mut status = 0u32;
        checked(WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut 4,
            null_mut(),
        ))?;
        if status != expected {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let mut response = vec![0u8; LIMIT + 1];
        let (start, mut used) = (Instant::now(), 0);
        while used < response.len() {
            if control.stopped() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if start.elapsed() > Duration::from_secs(20) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut read = 0;
            let tail = &mut response[used..];
            checked(WinHttpReadData(
                req.0,
                tail.as_mut_ptr().cast(),
                tail.len() as u32,
                &mut read,
            ))?;
            if read == 0 {
                response.truncate(used);
                return Ok(response);
            }
            used += read as usize;
        }
        Err(io::ErrorKind::InvalidData.into())
    }
}

fn account(raw: &[u8], now: OffsetDateTime) -> Option<(String, String)> {
    let value = serde_json::from_slice::<Value>(raw).ok()?;
    let seen = OffsetDateTime::parse(value["seen"].as_str()?, &Rfc3339).ok()?;
    let id = value["account"].as_str()?;
    let name = value["accountName"].as_str()?;
    if seen <= now - time::Duration::minutes(4)
        || id.len() != 64
        || !id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
        || name.trim().is_empty()
        || name.encode_utf16().count() > 128
        || name.chars().any(char::is_control)
    {
        return None;
    }
    Some((id.to_owned(), name.to_owned()))
}

fn jobs_pending(bytes: &[u8], target: &str) -> io::Result<bool> {
    let response: Value = serde_json::from_slice(bytes)?;
    let jobs = response["jobs"]
        .as_array()
        .ok_or(io::ErrorKind::InvalidData)?;
    if jobs.len() > 2 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut pending = false;
    for job in jobs {
        if job["operation"] == "install" {
            continue;
        }
        if job["target"] != target
            || !matches!(job["operation"].as_str(), Some("repair" | "rollback"))
            || job["packageId"] != "remote-debugger"
            || job["account"] != "-"
            || !job["signature"].as_str().is_some_and(|s| s.len() == 88)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        pending = true;
    }
    Ok(pending)
}

type Advertised = (String, String, Instant);

fn poll(
    install: &Install,
    control: &Control,
    last: &mut Option<Advertised>,
) -> io::Result<Duration> {
    install.validate()?;
    if install.exists("removing") || !install.exists("enrolled.txt") {
        return Ok(MINUTE);
    }
    let id = install.identity()?;
    let target = id.fingerprint();
    if !install.matches("enrolled.txt", target) {
        return Ok(MINUTE);
    }
    let (account, name) = install
        .read(r"Private\console.json", LIMIT)
        .ok()
        .and_then(|bytes| account(&bytes, OffsetDateTime::now_utc()))
        .unwrap_or_default();
    if last
        .as_ref()
        .is_none_or(|(t, a, at)| t != target || a != &account || at.elapsed() >= 3 * MINUTE)
    {
        let body = serde_json::to_vec(&json!({"account": account, "accountName": name}))?;
        // Reporting presence must not prevent repair of a damaged installation.
        if request(&id, Some(&body), control).is_ok() {
            *last = Some((target.to_owned(), account, Instant::now()));
        }
    }
    if control.stopped() {
        return Ok(MINUTE);
    }
    let pending = jobs_pending(&request(&id, None, control)?, target)?;
    install.remove(ERROR);
    // The pinned helper independently verifies the signature and enrolled target.
    if pending {
        install.job("maintenance", control)?;
    }
    Ok(MINUTE)
}

pub fn run(install: &Install, control: &Control) {
    control.wait_for(|s| s.recovery_attempted);
    let mut last = None;
    while !control.stopped() {
        let delay = poll(install, control, &mut last).unwrap_or_else(|e| {
            install.record(ERROR, e);
            MINUTE
        });
        control.wait(delay, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_or_invalid_replies_never_launch_a_transaction() {
        let job = json!({"target":"local","operation":"repair","signature":"A".repeat(88),
            "packageId":"remote-debugger","account":"-"});
        let queue = json!({"jobs": [job]}).to_string();
        assert!(jobs_pending(queue.as_bytes(), "local").unwrap());
        assert!(jobs_pending(queue.as_bytes(), "other").is_err());
        let old = json!({"operation":"install","packageId":"solitaire-collection"});
        let pending = |jobs| jobs_pending(json!({"jobs":jobs}).to_string().as_bytes(), "local");
        assert!(!pending(json!([old])).unwrap());
        assert!(pending(json!([old, job])).unwrap());
        let mut wrong = job.clone();
        wrong["packageId"] = json!("solitaire-collection");
        assert!(pending(json!([old, wrong])).is_err());
        assert!(pending(json!([old, old, job])).is_err());
        assert!(!jobs_pending(br#"{"jobs":[]}"#, "local").unwrap());
        assert!(jobs_pending(br#"{"jobs":[{}]}"#, "local").is_err());
        assert!(jobs_pending(br#"{}"#, "local").is_err());
    }

    #[test]
    fn stale_mailbox_does_not_advertise_the_previous_user() {
        let now = OffsetDateTime::parse("2026-01-01T12:00:00Z", &Rfc3339).unwrap();
        let body = json!({"account": "A".repeat(64), "accountName": "Fixture", "seen": "2026-01-01T12:00:00Z"}).to_string();
        assert!(account(body.as_bytes(), now).is_some());
        assert!(account(body.as_bytes(), now + time::Duration::minutes(4)).is_none());
    }
}
