//! Payload-free incident history for one controller window. Only fixed failure
//! names and protocol error codes are stored. No exception messages or arguments.
use super::{SelectionWriter, VERSION};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use time::{Date, Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::Storage::FileSystem::*;

const RETENTION: Duration = Duration::days(30);
const MAX_GROUPS: usize = 32;

pub(super) struct Failure<'a> {
    pub name: &'static str,
    pub error: &'a io::Error,
    pub machine: &'a str,
    pub peer: &'a str,
    pub session: i64,
    pub route: &'a str,
    pub signing_in: bool,
    pub connected: bool,
}

impl Failure<'_> {
    fn event(&self, at: &str) -> Option<Value> {
        if self.error.kind() == io::ErrorKind::Interrupted
            || !matches!(
                self.name,
                "synchronization_failed"
                    | "stream_failed"
                    | "stream_interrupted"
                    | "connection_lost"
                    | "route_failed"
            )
        {
            return None;
        }
        let code = rd_controller::remote_error_code(self.error).or(match self.error.kind() {
            io::ErrorKind::TimedOut => Some("timeout"),
            io::ErrorKind::PermissionDenied => Some("access_denied"),
            _ => None,
        });
        Some(json!({"at":at,"name":self.name,"errorCode":code,"context":{
            "machine":self.machine,"role":"controller","version":VERSION,
            "peerFingerprint":self.peer,"session":self.session.to_string(),"route":self.route,
            "connected":self.connected,"signingIn":self.signing_in}}))
    }
}

fn same(a: &Value, b: &Value) -> bool {
    a["name"] == b["name"]
        && a["errorCode"] == b["errorCode"]
        && ["machine", "session", "peerFingerprint", "signingIn"]
            .iter()
            .all(|&key| a["context"][key] == b["context"][key])
        && (a["name"] != "route_failed" || a["context"]["route"] == b["context"]["route"])
}

struct Group {
    first: Date,
    last: OffsetDateTime,
    report: Value,
}
#[derive(Default)]
pub(super) struct Log {
    recent: VecDeque<(OffsetDateTime, Value)>,
    groups: VecDeque<Group>,
    pending: Arc<Mutex<VecDeque<(PathBuf, Value)>>>,
    writer: SelectionWriter,
}
impl Log {
    pub fn record(
        &mut self,
        root: &Path,
        failure: Failure<'_>,
        now: OffsetDateTime,
    ) -> Option<Value> {
        let at = now.format(&Rfc3339).ok()?;
        let event = failure.event(&at)?;
        self.recent
            .retain(|(when, _)| *when <= now && now - *when <= Duration::minutes(1));
        self.recent.push_back((now, event.clone()));
        if self.recent.len() > 256 {
            self.recent.pop_front();
        }
        self.groups.retain(|g| {
            g.first > (now - RETENTION).date()
                && g.last <= now
                && now - g.last < Duration::minutes(2)
        });
        let group = if let Some(i) = self
            .groups
            .iter()
            .position(|g| same(&g.report["failure"], &event))
        {
            let mut item = self.groups.remove(i)?;
            item.last = now;
            item.report["lastSeen"] = json!(at);
            item.report["occurrences"] =
                json!((item.report["occurrences"].as_i64()? + 1).min(i32::MAX as i64));
            item
        } else {
            let history: Vec<_> = self
                .recent
                .iter()
                .map(|(_, e)| e)
                .filter(|e| {
                    e["context"]["peerFingerprint"] == event["context"]["peerFingerprint"]
                        && e["context"]["session"] == event["context"]["session"]
                })
                .collect();
            Group {
                first: now.date(),
                last: now,
                report: json!({"id":uuid::Uuid::new_v4().simple().to_string(),
                "firstSeen":at,"lastSeen":at,"occurrences":1,"failure":event,"history":history}),
            }
        };
        let report = group.report.clone();
        let name = format!(
            "{}-incident-{}.json",
            group.first.to_string().replace('-', ""),
            report["id"].as_str()?
        );
        self.groups.push_back(group);
        if self.groups.len() > MAX_GROUPS {
            self.groups.pop_front();
        }
        let path = root.join("support-reports").join(name);
        let pending = self.pending.clone();
        if let Ok(mut queue) = pending.lock() {
            queue.retain(|(old, _)| old != &path);
            if queue.len() == MAX_GROUPS {
                queue.pop_front();
            }
            queue.push_back((path, report.clone()));
        }
        // Serialize replacements off the UI thread. A retry can only replace
        // the queued snapshot for its own incident, never an unrelated one.
        let root = root.to_path_buf();
        let _ = self.writer.queue(move || {
            let Ok(mut queue) = pending.lock() else {
                return;
            };
            let jobs = std::mem::take(&mut *queue);
            drop(queue);
            let Ok(_held) = folder(&root, true) else {
                return;
            };
            let _ = prune(&root, now);
            for (file, value) in jobs {
                if let Ok(bytes) = serde_json::to_vec(&value)
                    && bytes.len() <= 8 * 1024 * 1024
                    && rd_update_job::durable::safe(&file).is_ok()
                {
                    let _ = crate::preferences::write_file(file, &bytes);
                }
            }
        });
        Some(report)
    }
}

fn folder(root: &Path, create: bool) -> io::Result<[File; 2]> {
    fn pin(path: &Path) -> io::Result<File> {
        let handle = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let info = handle.metadata()?;
        if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(handle)
    }
    rd_update_job::durable::safe(root)?;
    let parent = pin(root)?;
    let dir = root.join("support-reports");
    if create
        && let Err(e) = fs::create_dir(&dir)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    Ok([parent, pin(&dir)?])
}

fn owned(name: &str) -> Option<Date> {
    let (day, rest) = name.split_once('-')?;
    if day.len() != 8 || !day.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id = if let Some(events) = rest.strip_prefix("events-") {
        events.strip_suffix(".jsonl")?
    } else {
        let incident = rest.strip_prefix("incident-")?;
        incident
            .strip_suffix(".json")
            .or_else(|| incident.strip_suffix(".json.new"))?
    };
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    Date::from_calendar_date(
        day[..4].parse().ok()?,
        day[4..6].parse::<u8>().ok()?.try_into().ok()?,
        day[6..].parse().ok()?,
    )
    .ok()
}

fn remove_expired(path: &Path) -> io::Result<()> {
    let file = File::options()
        .access_mode(FILE_READ_ATTRIBUTES | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let delete = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: mark only this checked regular file, never a path looked up again.
    unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0
            || info.nNumberOfLinks != 1
            || info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)
                != 0
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const delete).cast(),
            size_of_val(&delete) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(super) fn prune(root: &Path, now: OffsetDateTime) -> io::Result<()> {
    static LAST: Mutex<Option<(PathBuf, Date)>> = Mutex::new(None);
    let mut day = LAST.lock().map_err(|_| io::ErrorKind::Other)?;
    if day
        .as_ref()
        .is_some_and(|(path, date)| path == root && *date == now.date())
    {
        return Ok(());
    }
    let _held = folder(root, false)?;
    let cutoff = (now - RETENTION).date();
    for entry in fs::read_dir(root.join("support-reports"))? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .and_then(owned)
            .is_some_and(|date| date <= cutoff)
        {
            let _ = remove_expired(&entry.path());
        }
    }
    *day = Some((root.to_owned(), now.date()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_preserve_the_first_report_and_retention_only_removes_owned_files() -> io::Result<()>
    {
        let root = std::env::temp_dir().join(format!("rd-incidents-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let mut log = Log::default();
        let at = OffsetDateTime::now_utc().replace_time(time::Time::MIDNIGHT) + Duration::hours(1);
        let error = io::Error::other("private clipboard or password");
        let mut record = |seconds, peer, route| {
            log.record(
                &root,
                Failure {
                    name: "route_failed",
                    error: &error,
                    machine: "fixture",
                    peer,
                    session: 1,
                    route,
                    connected: true,
                    signing_in: false,
                },
                at + Duration::seconds(seconds),
            )
            .unwrap()
        };
        let first = record(0, "one", "Direct LAN");
        let again = record(10, "one", "Direct LAN");
        assert_eq!(again["id"], first["id"]);
        assert_eq!(again["occurrences"], 2);
        assert_eq!(again["firstSeen"], first["firstSeen"]);
        let other = record(20, "one", "Direct WAN");
        assert_ne!(other["id"], first["id"]);
        assert_ne!(record(30, "two", "Direct LAN")["id"], first["id"]);
        assert_ne!(record(130, "one", "Direct LAN")["id"], first["id"]);
        drop(log);
        let directory = root.join("support-reports");
        let reports = rd_desktop_cli::recent_errors(&root, "one", "fixture", "")?;
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[1]["id"], other["id"]);
        let rows = fs::read_dir(&directory)?
            .map(|e| fs::read_to_string(e?.path()))
            .collect::<io::Result<Vec<_>>>()?;
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|row| !row.contains("private clipboard")));
        assert!(rows.iter().any(|row| row.contains("\"occurrences\":2")));
        let keep = directory.join("20010230-incident-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.json");
        fs::write(&keep, "not a real date")?;
        let log = directory.join("20010101-events-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.jsonl");
        fs::write(&log, "old event")?;
        prune(&root, at + RETENTION)?;
        assert!(!log.exists());
        assert_eq!(fs::read_dir(&directory)?.count(), 1);
        assert!(keep.exists());
        fs::remove_dir_all(root)
    }
}
