//! Local diagnostics for the primary workspace that holds this profile's claim.
use crate::{App, Page, devices::incidents, model::View};
use rd_update_job::durable;
use serde_json::{Value, json};
use std::path::Path;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Default)]
pub(super) struct Run {
    started: bool,
    marker: Option<Vec<u8>>,
    last_sample: Option<OffsetDateTime>,
}

fn context(app: &App) -> Value {
    let view = &app.view;
    let status = &view.status;
    let controller = status.connected || status.connecting;
    let peer = app.active_peer.as_ref().filter(|_| controller);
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
        "version":incidents::APP_VERSION,"session":app.local.generation.to_string(),
        "route":if controller {status.route.as_str()} else {""},
        "connected":status.connected && !status.reconnecting,
        "freshFrame":frame.is_some() && playback.is_some_and(|p| p.fresh()),
        "inputEnabled":enabled,"inputSuspended":enabled && !view.viewer.input_allowed,
        "focused":view.page == Page::Screen && app.input.focused,
        "frameAgeMs":frame.map(|f| f.received.elapsed().as_millis()),
        "screenRoute":transports.screen_route,
        "screenTransport":transports.screen,"heartbeatTransport":transports.heartbeat,
        "peerFingerprint":peer.map_or("", |p| p.fingerprint.as_str()),
        "signingIn":frame.is_some_and(|f| f.signed_out)
    })
}

// A stale marker is not a trusted event. Recover only the local identity,
// numeric version/session and explicit plan flag, never arbitrary stored text.
fn previous(path: &Path, machine: &str, now: OffsetDateTime) -> Option<(bool, Value)> {
    let marker: Value = durable::decode(&durable::read(path, 16 * 1024).ok()?).ok()?;
    let at = OffsetDateTime::parse(marker["at"].as_str()?, &Rfc3339).ok()?;
    let c = &marker["context"];
    let version = c["version"].as_str()?;
    let session = c["session"].as_str()?.parse::<i64>().ok()?;
    if !(Duration::ZERO..=Duration::days(30)).contains(&(now - at))
        || c["machine"] != machine
        || !matches!(c["role"].as_str()?, "agent" | "controller")
        || !(2..=4).contains(&version.split('.').count())
        || !version
            .split('.')
            .all(|n| (1..=5).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some((
        marker["planned"].as_bool()?,
        json!({"machine":machine,"role":c["role"],
        "version":version,"session":session.to_string()}),
    ))
}

impl Run {
    pub(super) fn observe(&mut self, app: &mut App, closing: bool) {
        if app.isolated {
            return;
        }
        let now = OffsetDateTime::now_utc();
        let active = app.view.status.connected
            || app.view.status.connecting
            || app.local.receiver && app.view.presence.receiving;
        if self.started && !closing && (!active || !self.due(now)) {
            return;
        }
        let context = context(app);
        self.record(&mut app.view, context, active, closing, now);
    }

    fn due(&self, now: OffsetDateTime) -> bool {
        self.last_sample
            .is_none_or(|last| now - last >= Duration::seconds(5))
    }

    fn record(
        &mut self,
        view: &mut View,
        context: Value,
        active: bool,
        closing: bool,
        now: OffsetDateTime,
    ) {
        let root = &view.root;
        let log = &mut view.devices.incidents;
        let path = root.join("support-reports").join("running.json");
        if !self.started {
            self.started = true;
            if let Ok(_held) = incidents::folder(root, true) {
                if let Some((planned, old)) = previous(&path, &view.machine, now) {
                    let name = if planned {
                        "returned_after_planned_restart"
                    } else {
                        "previous_process_ended_unexpectedly"
                    };
                    log.observe(root, name, old, !planned, now);
                }
                if let Ok(at) = now.format(&Rfc3339)
                    && let Ok(bytes) =
                        serde_json::to_vec(&json!({"at":at,"context":context,"planned":false}))
                    && durable::save(&path, &bytes).is_ok()
                {
                    self.marker = Some(bytes);
                }
            }
            log.observe(root, "application_started", context.clone(), false, now);
        }
        if closing {
            log.observe(root, "application_closed", context, false, now);
            if let Some(ours) = self.marker.take()
                && let Ok(_held) = incidents::folder(root, false)
                && durable::read(&path, ours.len()).is_ok_and(|bytes| bytes == ours)
            {
                let _ = incidents::remove_expired(&path);
            }
        } else if active {
            self.last_sample = Some(now);
            log.observe(root, "support_state", context, false, now);
        }
    }
}

#[test]
fn primary_run_recovers_only_a_recent_local_marker_and_closes_cleanly() -> std::io::Result<()> {
    use std::fs;
    let mut view = crate::accessibility::tests::test_view();
    let root = std::env::temp_dir().join(format!("rd-run-{}", uuid::Uuid::new_v4()));
    view.root = root.clone();
    let dir = root.join("support-reports");
    fs::create_dir_all(&dir)?;
    let path = dir.join("running.json");
    let at = OffsetDateTime::parse("2026-02-01T10:00:00Z", &Rfc3339).unwrap();
    let context = json!({"machine":view.machine,"role":"agent","version":"0.12.7.0","session":"0"});
    let mut old = json!({"at":at.format(&Rfc3339).unwrap(),"planned":true,"context":context});
    old["context"]["route"] = "untrusted marker text".into();
    durable::write(&path, &old)?;
    assert!(previous(&path, &view.machine, at + Duration::days(31)).is_none());
    let mut run = Run::default();
    run.record(&mut view, context.clone(), true, false, at);
    assert!(!run.due(at + Duration::seconds(4)) && run.due(at + Duration::seconds(5)));
    let mut next = Run::default(); // No clean close for the first run.
    next.record(&mut view, context, false, true, at + Duration::seconds(6));
    drop(view);
    assert!(!path.exists());
    let files = fs::read_dir(&dir)?
        .map(|e| fs::read_to_string(e?.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|s| !s.contains("untrusted marker text")));
    let journal = files.iter().find(|s| s.ends_with('\n')).unwrap();
    let names = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["name"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "returned_after_planned_restart",
            "application_started",
            "support_state",
            "previous_process_ended_unexpectedly",
            "application_started",
            "application_closed"
        ]
    );
    fs::remove_dir_all(root)
}
