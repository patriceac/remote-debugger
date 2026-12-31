//! Local diagnostics for a single controller or receiver. No command arguments,
//! passwords, clipboard content or screen data enter the event stream.
mod writer;
#[cfg(feature = "native-host")]
use super::VERSION;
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
    sync::Mutex,
};
use time::{Date, Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::Storage::FileSystem::*;

const RETENTION: Duration = Duration::days(30);
const MAX_GROUPS: usize = 32;
// MainForm used the four-part assembly version. Agent tool reports used three.
pub(crate) const APP_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), ".0");

pub(crate) fn context(app: &crate::App) -> Value {
    let view = &app.view;
    let status = &view.status;
    let peer = app.active_peer.as_ref();
    let controller = status.connected || status.connecting || peer.is_some();
    let playback = app.playback.as_ref();
    let transports = playback
        .map(|p| p.session.transport_info())
        .unwrap_or_default();
    let frame = playback.and_then(|p| {
        p.picture
            .as_ref()
            .filter(|f| p.last_drawn == Some((p.epoch, f.sequence)))
    });
    let enabled =
        controller && view.viewer.prefs.control && !view.viewer.view_only && !app.view_only;
    json!({
        "machine":peer.map_or(view.machine.as_str(), |p| &p.host),
        "role":if controller {"controller"} else {"agent"},
        "version":APP_VERSION,"session":app.local.generation.to_string(),
        "route":if controller {status.route.as_str()} else {""},
        "connected":status.connected && !status.reconnecting,
        "freshFrame":frame.is_some() && playback.is_some_and(|p| p.fresh()),
        "inputEnabled":enabled,"inputSuspended":enabled && !view.viewer.input_allowed,
        "focused":view.page == crate::Page::Screen && app.input.focused,
        "frameAgeMs":playback.and_then(|p| p.presented).map(|at| at.elapsed().as_secs_f64()*1000.0),
        "screenRoute":transports.screen_route,
        "screenTransport":transports.screen,"heartbeatTransport":transports.heartbeat,
        "peerFingerprint":peer.map_or("", |p| p.fingerprint.as_str()),
        "signingIn":frame.is_some_and(|f| f.signed_out)
    })
}

impl crate::App {
    pub(crate) fn report_event(&mut self, name: &'static str, error: Option<&io::Error>) {
        if self.isolated
            || self.closing
            || self.view.status.ending
            || error.and_then(rd_controller::remote_error_code) == Some("cancelled_or_timeout")
            || self.installed_busy && matches!(name, "clipboard_interrupted" | "input_failed")
        {
            return;
        }
        let context = context(self);
        self.view.devices.incidents.record(
            &self.view.root,
            name,
            context,
            error.is_some(),
            error,
            OffsetDateTime::now_utc(),
        );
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
pub(crate) struct Log {
    recent: VecDeque<(OffsetDateTime, Value)>,
    groups: VecDeque<Group>,
    writer: Option<writer::Writer>,
}
impl Drop for Log {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take() {
            writer.finish();
        }
    }
}

#[cfg(feature = "native-host")]
#[derive(Default)]
pub struct AgentReports(Mutex<Log>);

#[cfg(feature = "native-host")]
impl AgentReports {
    /// The receiver supplies only its validated audit operation and error code.
    pub fn record(&self, root: &Path, operation: &str, error: Option<&str>, now: OffsetDateTime) {
        let Ok(machine) = rd_local_api::machine_name() else {
            return;
        };
        let Ok(mut log) = self.0.lock() else { return };
        let event = json!({"name":operation,"errorCode":error,
            "context":{"machine":machine,"role":"agent","version":VERSION}});
        log.save(
            root,
            event,
            error.is_some_and(|code| code != "cancelled_or_timeout"),
            now,
        );
    }
}

impl Log {
    pub(crate) fn record(
        &mut self,
        root: &Path,
        name: &'static str,
        context: Value,
        incident: bool,
        error: Option<&io::Error>,
        now: OffsetDateTime,
    ) -> Option<Value> {
        if error.is_some_and(|e| e.kind() == io::ErrorKind::Interrupted) {
            return None;
        }
        let code = error.and_then(|e| {
            rd_controller::remote_error_code(e).or(match e.kind() {
                io::ErrorKind::TimedOut => Some("timeout"),
                io::ErrorKind::PermissionDenied => Some("access_denied"),
                _ => None,
            })
        });
        self.save(
            root,
            json!({"name":name,"context":context,"errorCode":code}),
            incident,
            now,
        )
    }

    fn save(
        &mut self,
        root: &Path,
        mut event: Value,
        incident: bool,
        now: OffsetDateTime,
    ) -> Option<Value> {
        let at = now
            .replace_nanosecond(now.nanosecond() / 100 * 100)
            .ok()?
            .format(&Rfc3339)
            .ok()?
            .replace('Z', "+00:00");
        event["at"] = at.into();
        self.recent
            .retain(|(when, _)| *when <= now && now - *when <= Duration::minutes(1));
        self.recent.push_back((now, event.clone()));
        if self.recent.len() > 256 {
            self.recent.pop_front();
        }
        let report = if incident {
            self.group(&event, now)
        } else {
            None
        };
        if self.writer.is_none() {
            self.writer = writer::Writer::start(root).ok();
        }
        if let Some(writer) = &self.writer {
            writer.push(root, now, event, report.clone());
        }
        report.map(|(_, value)| value)
    }

    fn group(&mut self, event: &Value, now: OffsetDateTime) -> Option<(String, Value)> {
        let at = &event["at"];
        self.groups.retain(|g| {
            g.first > (now - RETENTION).date()
                && g.last <= now
                && now - g.last < Duration::minutes(2)
        });
        let group = if let Some(i) = self
            .groups
            .iter()
            .position(|g| same(&g.report["failure"], event))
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
        Some((name, report))
    }
}

pub(crate) fn folder(root: &Path, create: bool) -> io::Result<[File; 2]> {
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

pub(crate) fn remove_expired(path: &Path) -> io::Result<()> {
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
        let mut record =
            |seconds, peer, route| {
                log.record(
                &root, "route_failed",
                json!({"machine":"fixture","role":"controller","version":APP_VERSION,"session":"1",
                    "peerFingerprint":peer,"route":route,"connected":true,"signingIn":false}),
                true, Some(&error), at + Duration::seconds(seconds),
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
        assert_eq!(rows.len(), 5);
        let events = rows.iter().find(|r| r.ends_with('\n')).unwrap();
        assert_eq!(events.lines().count(), 5);
        assert!(
            events
                .lines()
                .all(|line| serde_json::from_str::<Value>(line).unwrap()["name"] == "route_failed")
        );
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
