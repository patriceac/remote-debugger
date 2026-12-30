//! Read the same payload-free incident records as IncidentLog. This command
//! never creates the directory or prunes the user's saved diagnostic files.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

const LIMIT: u64 = 8 * 1024 * 1024;

// Keep the report schema explicit. Unknown fields in a file (for example
// credentials or payload data accidentally logged by a newer build) must
// never appear in the CLI's read-only diagnostics.
macro_rules! record {
    ($name:ident { $($key:ident:$ty:ty),* $(,)? }) => {
        #[derive(Default,Serialize,Deserialize)]
        #[serde(rename_all="camelCase",default)]
        struct $name { $( $key:$ty, )* }
    };
}
record!(Report {
    id:String, first_seen:String, last_seen:String, occurrences:i32, failure:Event, history:Vec<Event>
});
record!(Event {
    at:String, name:String, context:Context, error_code:Option<String>,
    exception_type:Option<String>, h_result:Option<i32>, stack_trace:Option<String>
});
record!(Context {
    machine:String, role:String, version:String, session:String, route:String, connected:bool,
    fresh_frame:bool, input_enabled:bool, input_suspended:bool, focused:bool, frame_age_ms:Option<f64>,
    screen_route:String, screen_transport:String, heartbeat_transport:String, peer_fingerprint:String,
    signing_in:bool,desktop_timing:Option<DesktopTiming>,viewer_timing:Option<ViewerTiming>
});
record!(DesktopTiming {
    generation:i64, lost_to_observed_ms:Option<i64>, observed_to_ready_ms:i64, ready_to_capture_ms:i64,
    geometry_to_display_ms:Option<i64>, user_desktop_wait_ms:i64, transition:Option<Transition>,
    setup:Option<Setup>, repaint:Option<Repaint>, packet_ms:Option<i64>, decoded_ms:Option<i64>,
    released_ms:Option<i64>, first_bytes:Option<i32>
});
record!(ViewerTiming {
    generation:i64,transition_frames:i32,first_transition_ms:Option<i64>,first_desktop_ms:i64,
    elapsed_ms:i64,max_gap_ms:i64,max_visible_gap_ms:i64,max_black_ms:i64
});
record!(Transition {
    state:String,event_ms:Option<i64>,first_ms:Option<i64>,last_ms:Option<i64>,frames:i32,
    max_gap_ms:i64,wait_ms:Option<BTreeMap<String,i64>>,busy_replies:i32,max_pull_ms:i64,
    max_between_pulls_ms:i64,new_console_ms:Option<i64>,new_pipe_ms:Option<i64>
});
record!(Setup {
    wait_ms: i64,
    pipe_ms: i64,
    confirm_ms: i64
});
record!(Repaint {
    elapsed_ms:i64,polls:i32,busy:i32,off_desktop:i32,max_capture_ms:i64,max_wait_ms:i64,
    clock_ms:Option<i64>,first_switch_ms:Option<i64>,last_black_ms:Option<i64>
});

pub fn valid_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// DateTimeOffset is stored in 100 ns ticks. Both the CLI sort order and
// serialized values must agree for native (Z) and managed (+00:00) records.
fn timestamp(raw: &mut String, output: bool) -> Option<OffsetDateTime> {
    let at = OffsetDateTime::parse(raw, &Rfc3339).ok()?;
    if at.year() < 1 || at.offset().whole_minutes().unsigned_abs() > 14 * 60 {
        return None;
    }
    let at = at.replace_nanosecond(at.nanosecond() / 100 * 100).ok()?;
    if output {
        *raw = at.format(&Rfc3339).ok()?.replace('Z', "+00:00");
    }
    Some(at)
}

fn row(
    bytes: &[u8],
    id: &str,
    cutoff: OffsetDateTime,
    detailed: bool,
    matches: &impl Fn(&Event) -> bool,
) -> Option<(OffsetDateTime, Value)> {
    let mut report: Report =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).ok()?;
    let seen = timestamp(&mut report.last_seen, true)?;
    let first = timestamp(&mut report.first_seen, true)?;
    if report.id != id
        || first.checked_to_offset(time::UtcOffset::UTC)?.date() <= cutoff.date()
        || seen < cutoff
        || first > seen
        || report.occurrences < 1
        || report.history.len() > 256
        || report.failure.name.is_empty()
        || !matches(&report.failure)
    {
        return None;
    }
    for event in std::iter::once(&mut report.failure).chain(&mut report.history) {
        timestamp(&mut event.at, detailed)?;
    }
    let result = if detailed {
        serde_json::to_value(report).ok()?
    } else {
        let frame = &report.failure;
        if [
            frame.name.len(),
            frame.context.machine.len(),
            frame.context.version.len(),
        ]
        .into_iter()
        .any(|n| n > 4096)
        {
            return None;
        }
        json!({"id":report.id,"firstSeen":report.first_seen,"lastSeen":report.last_seen,
            "occurrences":report.occurrences,"name":frame.name,"machine":frame.context.machine,"version":frame.context.version})
    };
    Some((seen, result))
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let file = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.len() > LIMIT
        || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

pub fn read(root: &Path, filter: &str, cancel: &AtomicBool, budget: Duration) -> io::Result<Value> {
    let deadline = Instant::now() + budget;
    let reports = scan(
        root,
        filter,
        || {
            if cancel.load(Ordering::Acquire) {
                Err(io::ErrorKind::Interrupted.into())
            } else if Instant::now() >= deadline {
                Err(io::ErrorKind::TimedOut.into())
            } else {
                Ok(())
            }
        },
        !filter.is_empty(),
        if filter.is_empty() { 100 } else { 1 },
        |_| true,
    )?;
    Ok(json!({"reports":reports,"directory":root.join("support-reports")}))
}

/// Return the most recent two incidents for this device. A known fingerprint
/// takes precedence over a reused hostname or address.
pub fn recent_errors(
    root: &Path,
    fingerprint: &str,
    address: &str,
    alias: &str,
) -> io::Result<Vec<Value>> {
    scan(
        root,
        "",
        || Ok(()),
        true,
        2,
        |event| {
            let context = &event.context;
            if context.role != "controller"
                || !matches!(
                    event.name.as_str(),
                    "route_failed"
                        | "synchronization_failed"
                        | "connection_lost"
                        | "stream_interrupted"
                        | "stream_failed"
                )
            {
                return false;
            }
            if !context.peer_fingerprint.is_empty() {
                return context.peer_fingerprint.eq_ignore_ascii_case(fingerprint);
            }
            !context.machine.is_empty()
                && [address, alias]
                    .iter()
                    .any(|name| name.to_uppercase() == context.machine.to_uppercase())
        },
    )
}

fn scan(
    root: &Path,
    filter: &str,
    check: impl Fn() -> io::Result<()>,
    detailed: bool,
    limit: usize,
    matches: impl Fn(&Event) -> bool,
) -> io::Result<Vec<Value>> {
    check()?;
    if !filter.is_empty() && !valid_id(filter) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let directory = root.join("support-reports");
    let cutoff = OffsetDateTime::now_utc() - time::Duration::days(30);
    // IncidentLog prunes by UTC filename date before reading the contents.
    // Match that boundary without deleting files in the read-only CLI.
    let expired_through = cutoff.date().to_string().replace('-', "");
    // Hold the original directory without delete sharing for the full listing.
    let _folder = match crate::preferences::directory(&directory) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(vec![]);
        }
        Err(e) => return Err(e),
    };
    let mut rows = Vec::new();
    for entry in fs::read_dir(&directory)? {
        check()?;
        let Ok(file) = entry else {
            continue;
        };
        let name = file.file_name();
        let Some((date, id)) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".json"))
            .and_then(|s| s.split_once("-incident-"))
        else {
            continue;
        };
        if date.len() != 8
            || !date.bytes().all(|b| b.is_ascii_digit())
            || date <= expired_through.as_str()
            || !valid_id(id)
            || (!filter.is_empty() && id != filter)
        {
            continue;
        }
        if let Ok(bytes) = read_file(&file.path())
            && let Some(item) = row(&bytes, id, cutoff, detailed, &matches)
        {
            // Keep memory independent of how many incidents are on disk.
            let position = rows.partition_point(|(when, _)| *when >= item.0);
            rows.insert(position, item);
            rows.truncate(limit);
        }
    }
    check()?;
    Ok(rows.into_iter().map(|(_, data)| data).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn reports_preserve_managed_timestamp_precision_and_reject_invalid_event_dates() {
        let id = "a".repeat(32);
        let at = "2026-04-04T12:34:56.123456789Z";
        let mut report = json!({"id":id,"firstSeen":at,"lastSeen":at,"occurrences":1,
            "failure":{"at":at,"name":"stream_failed"},"history":[{"at":at}]});
        let read = |r: &Value, full| {
            row(
                &serde_json::to_vec(r).unwrap(),
                &id,
                OffsetDateTime::UNIX_EPOCH,
                full,
                &|_| true,
            )
        };
        let (_, detail) = read(&report, true).unwrap();
        let expected = "2026-04-04T12:34:56.1234567+00:00";
        assert_eq!(detail["firstSeen"], expected);
        assert_eq!(detail["failure"]["at"], expected);
        assert_eq!(detail["history"][0]["at"], expected);
        report["history"][0]["at"] = json!("invalid");
        assert!(read(&report, false).is_none());
    }

    #[test]
    fn incident_summary_and_detail_are_read_only_typed_and_bounded_by_retention() -> io::Result<()>
    {
        let now = OffsetDateTime::now_utc();
        let root = env::current_exe()?
            .with_file_name(format!("report-fixture-{}", now.unix_timestamp_nanos()));
        fs::create_dir(&root)?;
        let directory = root.join("support-reports");
        let cancel = AtomicBool::new(false);
        let budget = Duration::from_secs(60);
        assert_eq!(
            read(&root, "", &cancel, Duration::ZERO).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(read(&root, "", &cancel, budget)?["reports"], json!([]));
        assert!(!directory.exists());
        fs::create_dir(&directory)?;
        for (n, age, file_age) in [(1, 0, 0), (2, 1, 1), (3, 31, 31), (4, 0, 30)] {
            let id = format!("{n:032x}");
            let when = now - time::Duration::days(age);
            let date = when.format(&Rfc3339).unwrap();
            let tag = (now - time::Duration::days(file_age))
                .date()
                .to_string()
                .replace('-', "");
            let report = json!({"id":id,"firstSeen":date,"lastSeen":date,"occurrences":1,
                "failure":{"at":date,"name":"stream_interrupted","hResult":-1,"context":{
                    "machine":"Fixture","role":"controller","version":"0.12.7","token":"hidden",
                    "peerFingerprint":if n==1{"A".repeat(64)}else{String::new()},
                    "desktopTiming":{"transition":{"waitMs":{"black":42}}},
                    "viewerTiming":{"generation":4,"maxGapMs":1200,"maxVisibleGapMs":425,"maxBlackMs":250,"pixels":"hidden"}
                }},"history":[],"payload":"hidden"});
            fs::write(
                directory.join(format!("{tag}-incident-{id}.json")),
                report.to_string(),
            )?;
        }
        let id = format!("{:032x}", 1);
        let summaries = read(&root, "", &cancel, budget)?;
        assert_eq!(
            recent_errors(&root, &"a".repeat(64), "", "fixture")?.len(),
            2
        );
        assert_eq!(
            recent_errors(&root, &"B".repeat(64), "", "fixture")?.len(),
            1
        );
        assert!(recent_errors(&root, &"B".repeat(64), "", "other")?.is_empty());
        assert_eq!(summaries["reports"].as_array().unwrap().len(), 2);
        assert_eq!(summaries["reports"][0]["id"], id);
        assert!(summaries["reports"][0].get("failure").is_none());
        let details = read(&root, &id, &cancel, budget)?;
        let failure = &details["reports"][0]["failure"];
        assert_eq!(failure["hResult"], -1);
        let viewer = &failure["context"]["viewerTiming"];
        assert_eq!(viewer["maxVisibleGapMs"], 425);
        assert_eq!(viewer["maxBlackMs"], 250);
        assert_eq!(viewer["maxGapMs"], 1200);
        assert_eq!(
            failure["context"]["desktopTiming"]["transition"]["waitMs"]["black"],
            42
        );
        assert!(!details.to_string().contains("hidden"));
        assert_eq!(fs::read_dir(&directory)?.count(), 4);
        for entry in fs::read_dir(&directory)? {
            fs::remove_file(entry?.path())?;
        }
        fs::remove_dir(&directory)?;
        fs::remove_dir(&root)
    }
}
