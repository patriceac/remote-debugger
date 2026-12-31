//! Receiver ownership for a normal workspace, a registered console and the
//! network-only standby worker. Each owns one runtime until the last window
//! or authenticated service lease closes.
use super::{Application, PUBLISHER, Registration, deployment, host_launch, interactive};
use crate::{
    cli_platform::{broker_call, replacement_pending},
    receiver::{
        active::{Agent, Desktop, Forwarder},
        attended,
        host::rd_handoff_plan,
        private::Profile,
    },
    service_control,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_controller::{Controller, read_protected};
use rd_update_job::service;
use serde_json::{Value, json};
use std::{io, path::Path, time::Duration};

const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;
const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;
const SYSTEM: &str = "S-1-5-18";

pub(super) fn synchronize(app: &Application<'_>) -> io::Result<()> {
    let root = &app.root;
    let controller = rd_controller::is_admin(root);
    if controller {
        if !Controller::trial_profile(root) {
            return Err(DENIED.into());
        }
    } else if root.join("update-admin.dpapi").try_exists()?
        || !root.join("internet.dpapi").try_exists()?
    {
        // A broken controller key must never be treated as a receiver login.
        return Err(DENIED.into());
    }
    if !root.join("internet.dpapi").try_exists()? {
        // A LAN-only controller owns no machine-wide network registration.
        return Ok(());
    }
    let user = Registration::at(&app.paths, PUBLISHER, app.paths.config())?;
    if user.sid == SYSTEM || crate::user_context::standard_sid().as_deref() != Some(&user.sid) {
        return Err(DENIED.into());
    }
    let choice = root.join("support-enabled.json");
    let _saved = if choice.try_exists()? {
        Some(rd_update_job::pin_file(&choice)?)
    } else {
        None
    };
    let enabled = rd_desktop::receiver_enabled(root, controller);
    if enabled {
        // Only the existing registered login, with a validated protected profile
        // and identity, may initialize a first invitation. Never rotate one on
        // startup or reconstruct missing enrollment from command-line data.
        let _settings = rd_update_job::pin_file(&root.join("internet.dpapi"))?;
        let _identity = rd_update_job::pin_file(&root.join("identity.pfx.dpapi"))?;
        if !root.join("internet-invitation.dpapi").try_exists()? {
            Profile::start(root, true)?.ok_or(DENIED)?;
        }
        let _invitation = rd_update_job::pin_file(&root.join("internet-invitation.dpapi"))?;
        if !allowed(root) || !rd_local_api::trial::active_user() || rd_desktop::support_active() {
            return Err(DENIED.into());
        }
        return configure(root, true);
    }
    configure(root, false)
}

fn configure(root: &Path, enabled: bool) -> io::Result<()> {
    // The stdin client can only ask to synchronize the persisted preference.
    // The profile, path and invitation all come from the verified login.
    let mut args = json!({"enabled":false});
    if enabled && let Some(internet) = Controller::network_settings(root)? {
        let profile = Profile::load(root)?.ok_or(DENIED)?;
        let certificate = read_protected(&root.join("identity.pfx.dpapi"))?;
        let invitation = read_protected(&root.join("internet-invitation.dpapi"))?;
        if !(1..=16_384).contains(&certificate.len())
            || !(1..=2048).contains(&invitation.len())
            || !profile.current()
            || profile.identity().fingerprint() != rd_controller::device_fingerprint(root)?
        {
            return Err(DENIED.into());
        }
        args = json!({"enabled":true, "desktopRoot":root, "internet":internet,
            "certificate":STANDARD.encode(&certificate), "invitation":STANDARD.encode(&invitation)});
    } else if enabled {
        // A LAN-only setup has no background network identity to publish.
        return Ok(());
    }
    if broker_call("unattended.configure", args, 30, &|| false)?["enabled"] != enabled {
        return Err(INVALID.into());
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Receiver {
    claim: Option<Value>,
    agent: Option<Agent>,
    desktop: Option<Desktop>,
    notice: attended::SessionNotice,
    worker: Option<Forwarder>,
    started: bool,
}

fn allowed(root: &Path) -> bool {
    rd_desktop::receiver_enabled(root, rd_controller::is_admin(root))
}

fn broker(op: &str, args: Value) -> io::Result<Value> {
    broker_call(op, args, 6, &|| false)
}

impl Receiver {
    fn claim(&mut self, app: &Application<'_>, registered: bool) -> io::Result<bool> {
        if app.plan.borrow()["controllerOnly"] == true
            || !interactive()
            || !host_launch::application_path(&app.paths.product)
            || rd_local_api::trial::setup_pending(&app.root, &app.paths.product)
            || !app.paths.config().try_exists()?
            || app.machine_receiver()?
        {
            return Ok(false);
        }
        if !allowed(&app.root) {
            configure(&app.root, false)?;
            return Ok(false);
        }
        let mut response = broker("unattended.claim", json!({}))?;
        let transport = response["desktopTransport"].take();
        if transport.is_null() {
            return Ok(!registered && response["released"] == true);
        }
        if !Desktop::bound(&transport) {
            let _ = broker("unattended.releaseDesktop", json!({"end":false}));
            return Err(DENIED.into());
        }
        self.claim = Some(transport);
        Ok(true)
    }

    fn start(&mut self, app: &Application<'_>) -> io::Result<Value> {
        if std::mem::replace(&mut self.started, true) {
            return Err(INVALID.into());
        }
        self.listen(app)
    }

    fn listen(&mut self, app: &Application<'_>) -> io::Result<Value> {
        let plan = app.plan.borrow();
        let root = app.profile()?;
        let separate = !root.as_os_str().eq_ignore_ascii_case(app.root.as_os_str());
        if plan["controllerOnly"] == true || !separate && app.machine_receiver()? {
            return Ok(Value::Null);
        }
        if !allowed(&root) {
            return Ok(json!({"supportEnabled":false,"ready":false}));
        }
        if let Some(transport) = self.claim.as_ref() {
            self.desktop = Some(Desktop::start(&root, transport)?);
        } else {
            let local = separate || plan["loopbackOnly"] == true;
            // A per-login workspace must never compete for the machine
            // listener. An isolated profile cannot claim the registered port.
            if !local
                && service::standby(&app.paths)?
                && root.join("internet.dpapi").try_exists()?
            {
                return Ok(Value::Null);
            }
            self.agent = Some(Agent::start(
                &root,
                local,
                app.args.iter().any(|a| a == "--resume-restart"),
            )?);
        }
        self.status(app)
    }

    fn preference_changed(&mut self, app: &Application<'_>) -> io::Result<Value> {
        // Only a successful, authenticated local settings action can restart
        // an idle listener. Never restart one just because it has stopped.
        if !self.started
            || !app
                .profile()?
                .as_os_str()
                .eq_ignore_ascii_case(app.root.as_os_str())
            || !host_launch::application_path(&app.paths.product)
            || !rd_local_api::trial::active_user()
            || !Controller::trial_profile(&app.root)
        {
            return Err(DENIED.into());
        }
        if !rd_desktop::support_preference(&app.root) {
            self.release();
            return Ok(json!({"supportEnabled":false,"ready":false}));
        }
        if self.agent.is_none() && self.desktop.is_none() {
            self.listen(app)
        } else {
            self.status(app)
        }
    }

    fn status(&mut self, app: &Application<'_>) -> io::Result<Value> {
        let status = if let Some(agent) = &self.agent {
            agent.status()
        } else if let Some(desktop) = &self.desktop {
            desktop.status()
        } else {
            return Ok(Value::Null);
        };
        if status["current"] != true {
            self.release();
            return Ok(status);
        }
        let root = app.profile()?;
        let installed = root.as_os_str().eq_ignore_ascii_case(app.root.as_os_str());
        if let Some(started) = self.notice.window(&root, &status, installed)? {
            // Validate the generation under the receiver lock. A click
            // queued for an earlier share cannot affect its replacement.
            if let Some(agent) = &self.agent {
                if agent.end_if(started).is_ok() {
                    self.notice = attended::SessionNotice::default();
                }
                return Ok(agent.status());
            }
            if let Some(desktop) = &self.desktop {
                if desktop.end_if(started).is_ok() {
                    self.claim.take();
                    self.release();
                    return Ok(Value::Null);
                }
                return Ok(desktop.status());
            }
        }
        Ok(status)
    }

    fn worker(&mut self, app: &Application<'_>, request: &Value) -> io::Result<Value> {
        if request["session"] != 0
            || request["desktop"] != false
            || interactive()
            || self.worker.is_some()
            || !host_launch::application_path(&app.paths.product)
            || !service::standby(&app.paths)?
        {
            return Ok(3.into());
        }
        let registration = Registration::at(&app.paths, PUBLISHER, app.paths.config())?;
        if registration.sid == SYSTEM {
            return Ok(3.into());
        }
        // Both the broker and Profile::machine require the real service token.
        let initial = broker("unattended.attach", json!({}))?;
        if initial["active"] != true || initial["shuttingDown"] == true {
            return Ok(0.into());
        }
        let profile = Profile::machine(&app.paths.state.join("Unattended"), &registration.sid)?;
        self.worker = Some(Forwarder::start(profile, initial)?);
        Ok(1.into())
    }

    fn publish(&mut self, watch: bool) -> io::Result<Value> {
        let worker = self.worker.as_mut().ok_or(DENIED)?;
        let status = worker.status();
        let flags = 1
            | 64
            | if status["listening"] == true { 6 } else { 0 }
            | if status["paired"] == true { 8 } else { 0 }
            | if watch { 16 } else { 0 };
        let plan = rd_handoff_plan(flags);
        let args = json!({"handoff":null,"relayConnected":status["relay"]==true,
            "ready":plan&1!=0,"watchVideo":plan&2!=0,"watchMs":plan>>2});
        worker.apply(broker("unattended.attach", args)?)?;
        Ok(worker.status())
    }

    fn release(&mut self) {
        self.agent.take();
        self.desktop.take();
        self.notice = attended::SessionNotice::default();
        self.worker.take();
        if self.claim.take().is_some() {
            let _ = broker("unattended.releaseDesktop", json!({"end":false}));
        }
    }

    pub(super) fn operation(
        &mut self,
        app: &Application<'_>,
        action: &str,
        request: &Value,
    ) -> io::Result<Value> {
        match action {
            "Claim" => self.claim(app, false).map(Into::into),
            "ReceiverParent" => {
                let pid = request["pid"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or(INVALID)?;
                Ok((service::standby(&app.paths)?
                    && deployment::binding("TrialReady", app.assets)? == true
                    && service_control::inspect(false, pid).is_ok())
                .into())
            }
            "ReceiverAccess" => {
                let protected = Profile::load(&app.root)?.is_some_and(|p| p.current());
                Ok(
                    json!({"protected":protected,"removed":!protected,"admin":rd_controller::is_admin(&app.root),
                    "maintenance":rd_desktop::support_preference(&app.root),"pending":replacement_pending()?}),
                )
            }
            "ReceiverClaim" => self.claim(app, true).map(Into::into),
            "ReceiverNotice" => {
                if deployment::binding("TrialReady", app.assets)? != true || !allowed(&app.root) {
                    return Ok(false.into());
                }
                let transport = self.claim.as_ref().ok_or(DENIED)?;
                let desktop = Desktop::start(&app.root, transport)?;
                attended::registered(
                    &app.root,
                    || Ok(desktop.status()),
                    |started| desktop.end_if(started),
                )
                .map(Into::into)
            }
            "WorkerAttach" => self.worker(app, request),
            "WorkerStart" => Ok(self.worker.as_ref().ok_or(DENIED)?.status()),
            "WorkerWait" => {
                std::thread::sleep(Duration::from_secs(1));
                Ok(self.worker.as_ref().ok_or(DENIED)?.status())
            }
            "WorkerPublish" => self.publish(request["watch"] == true),
            "WindowStart" | "WindowTick" => {
                let result = if action == "WindowStart" {
                    self.start(app)
                } else if request["preferenceChanged"] == true {
                    self.preference_changed(app)
                } else {
                    self.status(app)
                };
                // A failed notice or stopped tray must never leave a sender
                // running without its local Stop control.
                Ok(result.unwrap_or_else(|e| {
                    self.release();
                    json!({"ready":false,"supportEnabled":false,"warning":e.to_string()})
                }))
            }
            "WindowStop" => {
                self.release();
                Ok(Value::Null)
            }
            _ => Err(INVALID.into()),
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.release()
    }
}
