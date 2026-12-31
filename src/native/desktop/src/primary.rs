//! A fallback launch already owns the workspace mutex. Its listener, receiver
//! status and controls must all belong to that same profile and UI thread.
use crate::{App, Page, Presence, preferences::Language, window};
use rd_local_api::Claim;
use serde_json::Value;
use std::{io, path::Path, time::Instant};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
mod run;

pub struct Primary<'a> {
    pub root: &'a Path,
    pub separate: bool,
    pub loopback: bool,
    pub controller_only: bool,
    pub start_in_tray: bool,
    pub language: Option<&'a str>,
    pub warning: Option<&'a str>,
}

fn receiver_status(
    status: &Value,
    enabled: bool,
    warning: Option<&str>,
    now: OffsetDateTime,
) -> Presence {
    let ready = status["ready"] == true;
    let receiving = status["receiving"] == true;
    let paired = receiving && status["current"] == true && status["paired"] == true;
    let reconnecting = paired && status["connected"] == false;
    let timestamp = |key: &str| {
        let text = status[key].as_str().filter(|_| paired)?;
        Some((text, OffsetDateTime::parse(text, &Rfc3339).ok()?))
    };
    let started = timestamp("startedUtc");
    let deadline = timestamp("disconnectDeadlineUtc").filter(|_| reconnecting);
    let pairing_code = status["pairingCode"]
        .as_str()
        .filter(|s| ready && !receiving && s.len() == 6 && s.bytes().all(|d| d.is_ascii_digit()))
        .map(str::to_owned);
    Presence {
        ready,
        receiving,
        reconnecting,
        mobile_controller: status["mobileController"].as_bool().filter(|_| paired),
        started_utc: started.map(|(text, _)| text.to_owned()),
        disconnect_deadline_utc: deadline.map(|(text, _)| text.to_owned()),
        receiving_minutes: started.map(|(_, at)| (now - at).whole_minutes().max(0) as u64),
        reconnect_seconds: deadline
            .filter(|(_, at)| *at > now)
            .map(|(_, at)| (at - now).whole_seconds() as u64),
        busy: status["busy"] == true || receiving,
        pairing_code,
        relay: status["relay"] == true,
        support_enabled: status["supportEnabled"].as_bool().unwrap_or(enabled),
        warning: status["warning"]
            .as_str()
            .or_else(|| status.as_str())
            .or(warning)
            .map(str::to_owned),
        ..Default::default()
    }
}

impl App {
    fn host_status(&mut self, status: &Value, warning: Option<&str>) {
        if status["relaunch"] == true || status == true {
            self.request_exit();
            return;
        }
        let owned = status["agentRunning"] == true;
        if self.local.separate || self.local.receiver || owned || status.is_object() {
            self.local.receiver = owned;
            let mut presence = receiver_status(
                status,
                self.view.presence.support_enabled,
                warning,
                OffsetDateTime::now_utc(),
            );
            presence.busy |= self.installed_busy;
            if self.view.presence != presence {
                self.view.presence = presence;
                self.dirty = true;
            }
        } else if let Some(message) = status.as_str().or(warning) {
            self.view.presence.warning = Some(message.into());
        }
    }
}

pub fn run_primary(
    launch: Primary<'_>,
    claim: Claim,
    start: impl FnOnce() -> io::Result<Value>,
    tick: impl Fn(bool) -> io::Result<Value>,
) -> io::Result<()> {
    let mut app = App::with_profile(launch.root.into(), &[], launch.separate, launch.loopback);
    if let Some(language) = launch.language {
        // A launch override must not rewrite this profile's saved preference.
        app.view.language = match Language::from_code(language) {
            Language::System => Language::English,
            other => other,
        };
    }
    if !launch.controller_only {
        app.view.set_page(Page::Give);
    }
    if launch.start_in_tray {
        app.local.hidden_since = Some(Instant::now());
    }
    let tx = app.tx.clone();
    let target = if launch.separate {
        None
    } else {
        Some(format!("local-{}", rd_local_api::identifier()?))
    };
    app.local.instance = Some(claim.listen(target, move |event| {
        tx.send(crate::Event::Local(event)).is_ok()
    })?);
    let status = start()?;
    let warning = status["warning"]
        .as_str()
        .or_else(|| status.as_str())
        .or(launch.warning);
    app.host_status(&status, warning);
    if !launch.controller_only && status.is_null() {
        app.restore_support();
    }
    if let Some(message) = warning {
        app.view.status.message = message.into();
    }
    let mut run = run::Run::default();
    window::run(app, |app, closing| {
        if !closing {
            let changed = std::mem::take(&mut app.local.support_changed);
            match tick(changed) {
                Ok(update) => app.host_status(&update, warning),
                Err(error) => app.host_status(&Value::Null, Some(&error.to_string())),
            }
        }
        run.observe(app, closing);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paired_receiver_reports_a_temporary_loss_of_contact() {
        let start = "2026-02-01T09:00:00Z";
        let deadline = "2026-02-01T10:10:00Z";
        let now = OffsetDateTime::parse("2026-02-01T10:03:00Z", &Rfc3339).unwrap();
        let mut status = json!({"current":true,"paired":true,"receiving":true,"connected":false,
            "ready":true,"startedUtc":start,"disconnectDeadlineUtc":deadline,"mobileController":false});
        let lost = receiver_status(&status, true, None, now);
        assert_eq!(lost.receiver_state(lost.receiving), "reconnecting");
        assert_eq!(lost.started_utc.as_deref(), Some(start));
        assert_eq!(lost.mobile_controller, Some(false));
        assert_eq!(lost.disconnect_deadline_utc.as_deref(), Some(deadline));
        let mut view = crate::accessibility::tests::test_view();
        view.presence = lost;
        assert_eq!(view.readiness(), "ConnectionInterruptedHeading");
        assert_eq!(
            view.receiving_label().as_deref(),
            Some("Reconnexion en attente · 07:00")
        );
        let _drawing = crate::draw::Drawing::start().unwrap();
        view.page = Page::Give;
        for (dark, ink) in [(false, 0x8b5e12), (true, 0xe7bc6a)] {
            let pixels =
                crate::charts::tests::raster(1280, 800, 96, dark, |c| view.draw(c, 1280, 800));
            assert_eq!(pixels[(27 + 16) * 1280 + 1280 - 28 - 274 + 16], ink);
        }
        view.presence = receiver_status(&status, true, None, now + time::Duration::seconds(1));
        assert_eq!(view.presence.reconnect_seconds, Some(419));
        view.presence = receiver_status(&status, true, None, now + time::Duration::minutes(7));
        assert_eq!(
            view.receiving_label().as_deref(),
            Some(view.text("WaitingForReconnection"))
        );
        status["connected"] = true.into();
        let back = receiver_status(&status, true, None, now);
        assert_eq!(back.receiver_state(back.receiving), "connected");
        assert!(back.disconnect_deadline_utc.is_none());
        view.presence = back;
        assert_eq!(
            view.receiving_label().as_deref(),
            Some("Connecté · assistance depuis 1 h 03")
        );
        view.presence = receiver_status(&status, true, None, now + time::Duration::minutes(1));
        assert_eq!(view.presence.receiving_minutes, Some(64));
        status["paired"] = false.into();
        status["receiving"] = false.into();
        let ended = receiver_status(&status, true, None, now);
        assert_eq!(ended.receiver_state(ended.receiving), "ready");
        assert!(ended.started_utc.is_none() && ended.mobile_controller.is_none());
    }

    #[test]
    fn only_a_waiting_local_receiver_displays_its_code() {
        let mut status = json!({"ready":true, "agentRunning":true, "pairingCode":"012345"});
        let current = |v: &Value| receiver_status(v, false, None, OffsetDateTime::UNIX_EPOCH);
        assert_eq!(current(&status).pairing_code.as_deref(), Some("012345"));
        status["receiving"] = true.into();
        assert!(current(&status).pairing_code.is_none());
        status["receiving"] = false.into();
        status["ready"] = false.into();
        assert!(current(&status).pairing_code.is_none());
        status["ready"] = true.into();
        status["pairingCode"] = "12345x".into();
        assert!(current(&status).pairing_code.is_none());
        assert!(!current(&status).support_enabled);
    }
}
