//! Only fixed operation names and validated request IDs belong in audit history.
//! Never persist the request, its payload, remote errors or local file paths.
use crate::receiver::operation::{Handler, classify};
use rd_update_job::durable;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::Mutex,
};
use time::{Date, OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::Storage::FileSystem::*;

const LIMIT: usize = 8 * 1024 * 1024;
const MAX_LINE: usize = 16384;
static HISTORY: Mutex<Option<(PathBuf, Date)>> = Mutex::new(None);

fn operation(request: &Value) -> Option<&str> {
    let op = request["operation"].as_str()?;
    match classify(op) {
        Handler::Heartbeat | Handler::Input | Handler::Clipboard => None,
        Handler::Unsupported
            if !matches!(
                op,
                "command"
                    | "cancel"
                    | "debug.attach"
                    | "debug.dump"
                    | "start"
                    | "stop"
                    | "restart"
                    | "screen.lock"
                    | "power.resume"
                    | "power.preflight"
                    | "power.cancelWait"
                    | "update.begin"
                    | "update.commit"
                    | "update.cancel"
                    | "update.status"
                    | "update.stage"
                    | "update.health"
                    | "update.release"
                    | "update.resume"
                    | "maintenance.repairRD"
            ) =>
        {
            None
        }
        _ if matches!(op, "upload.chunk" | "file.read") => None,
        _ => Some(op),
    }
}

fn metadata(
    request: &Value,
    start: Option<&str>,
    end: &str,
    ok: bool,
    code: Option<&str>,
    version: Option<&str>,
) -> Option<Value> {
    let op = operation(request)?;
    let error = if ok {
        None
    } else {
        Some(
            code.filter(|s| {
                matches!(
                    *s,
                    "unsupported"
                        | "access_denied"
                        | "cancelled_or_timeout"
                        | "invalid_request"
                        | "timeout"
                        | "cancelled"
                )
            })
            .unwrap_or("operation_failed"),
        )
    };
    let mut row = json!({"operation":op,"start":start,"end":end,"ok":ok,"error":error});
    if let Some(id) = request["id"].as_str().filter(|v| rd_local_api::uuid(v)) {
        row["id"] = json!(id);
    }
    if let Some(v) = version.filter(|v| {
        !v.is_empty()
            && v.len() <= 32
            && v.split('.')
                .all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
    }) {
        row["toolVersion"] = json!(v);
    }
    Some(row)
}

fn retained(line: &[u8], now: OffsetDateTime) -> Option<Value> {
    if line.len() > MAX_LINE {
        return None;
    }
    let v: Value =
        serde_json::from_slice(line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line)).ok()?;
    let end = v["end"].as_str()?;
    let at = OffsetDateTime::parse(end, &Rfc3339).ok()?;
    if at < now - time::Duration::days(30) || at > now {
        return None;
    }
    let start = v["start"]
        .as_str()
        .filter(|s| OffsetDateTime::parse(s, &Rfc3339).is_ok());
    metadata(
        &v,
        start,
        end,
        v["ok"].as_bool()?,
        v["error"].as_str(),
        v["toolVersion"].as_str(),
    )
}

fn contents(path: &Path) -> io::Result<Vec<u8>> {
    match durable::read(path, LIMIT + MAX_LINE) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        r => r,
    }
}

fn prune(path: &Path, now: OffsetDateTime) -> io::Result<()> {
    let source = contents(path)?;
    if source.is_empty() {
        return Ok(());
    }
    let mut kept = Vec::new();
    for row in source
        .split(|c| *c == b'\n')
        .filter_map(|line| retained(line, now))
    {
        serde_json::to_writer(&mut kept, &row)?;
        kept.push(b'\n');
    }
    if kept != source {
        durable::save(path, &kept)?;
    }
    Ok(())
}

fn single_file(info: &BY_HANDLE_FILE_INFORMATION) -> bool {
    info.nNumberOfLinks == 1
        && info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) == 0
}

fn append(path: &Path) -> io::Result<File> {
    durable::safe(path)?;
    let file = File::options()
        .read(true)
        .append(true)
        .create(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if !single_file(&info) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

pub(super) fn record(
    root: &Path,
    request: &Value,
    start: OffsetDateTime,
    ok: bool,
    code: Option<&str>,
) -> io::Result<()> {
    let now = OffsetDateTime::now_utc();
    let start = start.format(&Rfc3339).map_err(io::Error::other)?;
    let end = now.format(&Rfc3339).map_err(io::Error::other)?;
    let Some(row) = metadata(
        request,
        Some(&start),
        &end,
        ok,
        code,
        Some(env!("CARGO_PKG_VERSION")),
    ) else {
        return Ok(());
    };
    let mut line = serde_json::to_vec(&row)?;
    line.push(b'\n');
    let mut last = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let path = root.join("history.jsonl");
    let previous = durable::suffix(&path, ".previous");
    if last
        .as_ref()
        .is_none_or(|(home, date)| home != root || *date != now.date())
    {
        prune(&path, now)?;
        prune(&previous, now)?;
        *last = Some((root.to_owned(), now.date()));
    }
    let mut file = append(&path)?;
    if file.metadata()?.len() > (LIMIT - line.len()) as u64 {
        drop(file);
        durable::replace(&path, &previous)?;
        file = append(&path)?;
    }
    file.write_all(&line)
}

pub(super) fn read(root: &Path, current: &dyn Fn() -> bool) -> io::Result<Value> {
    if !current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let bytes = {
        let _lock = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        contents(&root.join("history.jsonl"))?
    };
    let now = OffsetDateTime::now_utc();
    let mut list = Vec::new();
    for line in bytes.rsplit(|c| *c == b'\n') {
        if !current() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(row) = retained(line, now) {
            list.push(row);
        }
        if list.len() == 200 {
            break;
        }
    }
    list.reverse();
    Ok(Value::Array(list))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_only_keeps_bounded_public_metadata() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let root = home.path();
        let path = root.join("history.jsonl");
        let now = OffsetDateTime::now_utc();
        let end = now.format(&Rfc3339).unwrap();
        let old = (now - time::Duration::days(31)).format(&Rfc3339).unwrap();
        let data = (0..205)
            .map(|id| {
                json!({"id":format!("{id:032x}"),"operation":"system","ok":true,"end":end,
            "args":{"private":true},"versionEvidence":{"path":"private"}})
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let stale = json!({"operation":"network","end":old,"ok":true});
        std::fs::write(&path, format!("{data}\ninvalid\n{stale}\n"))?;
        let request = json!({"id":"private","operation":"windows","args":{"path":"private"}});
        record(root, &request, now, false, Some("private"))?;
        for op in [
            "power.private",
            "private",
            "ui.input",
            "upload.chunk",
            "clipboard.read",
            "session.heartbeat",
        ] {
            record(root, &json!({"operation":op}), now, true, None)?;
        }
        let rows = read(root, &|| true)?;
        assert_eq!(rows.as_array().unwrap().len(), 200);
        assert_eq!(rows[0]["id"], format!("{:032x}", 6));
        assert_eq!(rows[199]["error"], "operation_failed");
        assert!(rows[199].get("id").is_none());
        let file = std::fs::read_to_string(path)?;
        assert!(!file.contains("private") && !file.contains("network"));
        assert!(read(root, &|| false).is_err());
        Ok(())
    }
    #[test]
    fn append_rejects_multiple_links_directories_and_reparse_points() {
        let mut info = BY_HANDLE_FILE_INFORMATION {
            nNumberOfLinks: 1,
            ..Default::default()
        };
        assert!(single_file(&info));
        info.nNumberOfLinks = 2;
        assert!(!single_file(&info));
        info.nNumberOfLinks = 1;
        for flag in [FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_DIRECTORY] {
            info.dwFileAttributes = flag;
            assert!(!single_file(&info));
        }
    }
}
