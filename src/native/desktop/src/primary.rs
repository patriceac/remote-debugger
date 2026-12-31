//! A fallback launch already owns the workspace mutex. Its listener, receiver
//! status and controls must all belong to that same profile and UI thread.
use crate::{App, Page, Presence, preferences::Language, window};
use rd_local_api::Claim;
use serde_json::Value;
use std::{io, path::Path, time::Instant};

pub struct Primary<'a> {
    pub root: &'a Path,
    pub separate: bool,
    pub loopback: bool,
    pub controller_only: bool,
    pub start_in_tray: bool,
    pub language: Option<&'a str>,
    pub warning: Option<&'a str>,
}

fn receiver_status(status: &Value, enabled: bool, warning: Option<&str>) -> Presence {
    let ready = status["ready"] == true;
    let receiving = status["receiving"] == true;
    let pairing_code = status["pairingCode"]
        .as_str()
        .filter(|s| ready && !receiving && s.len() == 6 && s.bytes().all(|d| d.is_ascii_digit()))
        .map(str::to_owned);
    Presence {
        ready,
        receiving,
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
            let mut presence = receiver_status(status, self.view.presence.support_enabled, warning);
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
    let mut app = App::with_profile(
        launch.root.into(),
        &[],
        launch.separate,
        launch.loopback,
        false,
    );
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
    window::run(app, |app| {
        let changed = std::mem::take(&mut app.local.support_changed);
        match tick(changed) {
            Ok(update) => app.host_status(&update, warning),
            Err(error) => app.host_status(&Value::Null, Some(&error.to_string())),
        }
    })
}

/// The service lends only a display scope and an open lifetime pipe. This
/// workspace never loads a controller grant or accepts local API commands.
pub fn run_presence(
    root: &Path,
    scope: &str,
    mut current: impl FnMut() -> Option<bool>,
) -> io::Result<i32> {
    let mut claim = Claim::open(None)?;
    if !claim.acquire()? {
        return Ok(3);
    }
    let mut app = App::with_profile(root.into(), &[], false, false, true);
    app.local.presence_only = true;
    app.local.receiver = true;
    app.local.hidden_since = Some(Instant::now());
    let tx = app.tx.clone();
    app.local.instance = Some(claim.listen(None, move |event| match event {
        rd_local_api::Event::Activate => tx.send(crate::Event::Local(event)).is_ok(),
        rd_local_api::Event::Request(request) => {
            request.fail(
                "access_denied",
                "This window only displays support availability.",
            );
            true
        }
    })?);
    let update = |app: &mut App, enabled| {
        let mut presence = Presence::for_user(root);
        presence.ready = true;
        presence.scope = (!scope.is_empty()).then(|| scope.to_owned());
        presence.sharing = enabled;
        presence.busy |= app.installed_busy;
        if app.view.presence != presence {
            app.view.presence = presence;
            app.dirty = true;
        }
    };
    let Some(enabled) = current() else {
        return Ok(3);
    };
    update(&mut app, enabled);
    window::run(app, |app| match current() {
        Some(enabled) => update(app, enabled),
        None => app.request_exit(),
    })?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_waiting_local_receiver_displays_its_code() {
        let mut status = json!({"ready":true, "agentRunning":true, "pairingCode":"012345"});
        let current = |v: &Value| receiver_status(v, false, None);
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
