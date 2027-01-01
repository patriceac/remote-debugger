//! A single, explicitly confirmed operation on an existing Windows grant.
//! The return ticket authorizes a manual desktop handoff only. It never grants
//! access to the sign-in screen and is never persisted by the controller.
use super::{
    Desktop, Session, State, binary, cancelled, denied, expired, invalid, transient, wire,
};
use crate::SavedClient;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::timeout;
use zeroize::Zeroizing;

pub enum PowerStage {
    Countdown(Instant),
    Waiting(Instant),
    SignIn,
    Restoring,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PowerOutcome {
    Cancelled,
    ShutdownAccepted,
    RestartRequested,
    ManualSignIn,
    Ready,
    WaitStopped,
    ReleaseUnconfirmed,
}

enum Target {
    Viewer(Session),
    Saved(Box<SavedClient>, PathBuf),
}

pub struct PowerOperation {
    target: Target,
    desktop: Desktop,
    machine: String,
    restart_confirmation: Option<String>,
}

struct Hold<'a>(&'a State);
impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.0.power_pending.store(false, Ordering::Release);
        self.0.poll.notify_one();
    }
}

impl Target {
    fn check(&self) -> io::Result<()> {
        match self {
            Self::Viewer(session) => {
                if session.file_scope.is_some() || session.is_android() || session.reconnecting() {
                    return Err(denied());
                }
                session.state().require_owner()
            }
            Self::Saved(client, _) if client.is_android() => Err(denied()),
            Self::Saved(client, _) => client.check_current(),
        }
    }

    fn call(
        &self,
        op: &'static str,
        args: Value,
        seconds: u32,
        generation: i64,
        cancel: &AtomicBool,
    ) -> io::Result<Value> {
        self.check()?;
        match self {
            Self::Saved(client, _) if op == "session.heartbeat" => {
                let id = uuid::Uuid::new_v4().simple().to_string();
                wire::require(client.connected_call(op, args, &id, seconds as i32, cancel)?)
            }
            Self::Saved(client, _) => client.invoke(op, args, seconds, cancel),
            Self::Viewer(session) => {
                let state = session.state();
                session.runtime.block_on(async {
                    let exchange = async {
                        let (mut link,_) = state.route.open(false).await?;
                        state.require_owner()?;
                        if matches!(op, "power.issue" | "power.preflight" | "power.restartConfirmed") {
                            let live = state.desktop.borrow();
                            live.require_tools()?;
                            if live.generation != generation || !super::ToolAvailability::from_heartbeat(&live.report).power {
                                return Err(denied());
                            }
                        }
                        let mut request=state.request(op,args,seconds)?;
                        request.desktop_generation=generation;
                        wire::send(&mut link,&request).await?;
                        let result=wire::reply(&mut link,&request.id).await?;
                        state.require_owner()?;
                        Ok(result)
                    };
                    tokio::select! {
                        biased;
                        _ = cancelled(cancel) => Err(io::ErrorKind::Interrupted.into()),
                        result = timeout(Duration::from_secs(u64::from(seconds)+5),exchange) => result.map_err(expired)?,
                    }
                })
            }
        }
    }

    fn live(&self, cancel: &AtomicBool) -> io::Result<Desktop> {
        self.check()?;
        let desktop = match self {
            Self::Viewer(session) => session.state().desktop.borrow().clone(),
            Self::Saved(_, _) => {
                let report = self.call("session.heartbeat", json!({}), 5, 0, cancel)?;
                Desktop::parse(report, false, binary()?)?
            }
        };
        desktop.require_tools()?;
        if !super::ToolAvailability::from_heartbeat(&desktop.report).power {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Power operations are unavailable on this device.",
            ));
        }
        Ok(desktop)
    }

    fn forget(&self) -> io::Result<()> {
        match self {
            Self::Saved(client, root) => client.forget_if_current(root),
            Self::Viewer(session) => {
                session.state().forget();
                Ok(())
            }
        }
    }
}

fn checked_machine(data: &Value, expected: Option<&str>) -> io::Result<String> {
    let name = data["machine"].as_str().ok_or_else(denied)?;
    if name.trim().is_empty()
        || name.len() > 256
        || name.chars().any(char::is_control)
        || expected.is_some_and(|expected| !name.eq_ignore_ascii_case(expected))
    {
        return Err(denied());
    }
    Ok(name.into())
}

impl PowerOperation {
    pub fn viewer(session: Session, cancel: &AtomicBool) -> io::Result<Self> {
        Self::prepare(Target::Viewer(session), None, cancel)
    }

    pub fn saved(root: &Path, machine: &str, cancel: &AtomicBool) -> io::Result<Self> {
        let client = SavedClient::load(&root.join("controller.connection"), None)?;
        Self::prepare(
            Target::Saved(Box::new(client), root.to_owned()),
            Some(machine),
            cancel,
        )
    }

    fn prepare(target: Target, expected: Option<&str>, cancel: &AtomicBool) -> io::Result<Self> {
        let desktop = target.live(cancel)?;
        let machine = checked_machine(&desktop.report, expected)?;
        let restart_only = desktop.report["restartOnly"] == true;
        if restart_only && !matches!(target, Target::Viewer(_)) {
            return Err(denied());
        }
        let preflight =
            target.call("power.preflight", json!({}), 30, desktop.generation, cancel)?;
        checked_machine(&preflight, Some(&machine))?;
        let restart_confirmation = if restart_only {
            let nonce = preflight["restartConfirmation"]
                .as_str()
                .ok_or_else(denied)?;
            if nonce.len() != 36 || uuid::Uuid::try_parse(nonce).is_err() {
                return Err(denied());
            }
            Some(nonce.to_owned())
        } else {
            None
        };
        Ok(Self {
            target,
            desktop,
            machine,
            restart_confirmation,
        })
    }

    pub fn machine(&self) -> &str {
        &self.machine
    }

    // Consume this preflight exactly once. A transport failure can lead to
    // cancellation of this ID, never a repeated issue or a different device.
    pub fn confirmed(
        self,
        restart: bool,
        cancel: &AtomicBool,
        mut report: impl FnMut(PowerStage),
    ) -> io::Result<PowerOutcome> {
        let _hold = if let Target::Viewer(session) = &self.target {
            let state = session.state();
            let mut heartbeat = session.runtime.block_on(state.heartbeat.lock());
            state.require_owner()?;
            state.current(&self.desktop)?;
            if state.power_pending.swap(true, Ordering::AcqRel) {
                return Err(denied());
            }
            heartbeat.tls.take();
            state.poll.notify_one();
            Some(Hold(state))
        } else {
            None
        };
        let now = self.target.live(cancel)?;
        if !self.desktop.same(&now) || checked_machine(&now.report, Some(&self.machine)).is_err() {
            return Err(denied());
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(PowerOutcome::Cancelled);
        }
        if let Some(confirmation) = self.restart_confirmation.as_deref() {
            if !restart || now.report["restartOnly"] != true {
                return Err(denied());
            }
            let until = Instant::now() + Duration::from_secs(10);
            report(PowerStage::Countdown(until));
            if pause_until(until, cancel).is_err() {
                return Ok(PowerOutcome::Cancelled);
            }
            let result = self.target.call(
                "power.restartConfirmed",
                json!({"confirmation":confirmation}),
                10,
                self.desktop.generation,
                cancel,
            );
            match result {
                Ok(receipt) if receipt["restartRequested"] == true => {
                    self.target.forget()?;
                    return Ok(PowerOutcome::RestartRequested);
                }
                Err(e) if transient(&e) => {
                    self.target.forget()?;
                    return Ok(PowerOutcome::ReleaseUnconfirmed);
                }
                Err(e) => return Err(e),
                _ => return Err(denied()),
            }
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let action = if restart { "restart" } else { "shutdown" };
        let reply = self.target.call(
            "power.issue",
            json!({"operationId":id,"action":action,"oneTimeLogin":false}),
            30,
            self.desktop.generation,
            cancel,
        );
        let result = match reply {
            Ok(reply) => Issued::parse(reply, &id, action)
                .and_then(|issued| self.wait(issued, cancel, &mut report)),
            Err(e)
                if wire::remote_error_code(&e).is_some()
                    || e.kind() == io::ErrorKind::PermissionDenied =>
            {
                return Err(e);
            }
            Err(e) => Err(e),
        };
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                let cleanup = AtomicBool::new(false);
                let ids = json!({"operationId":id});
                if self
                    .target
                    .call(
                        "power.cancel",
                        ids.clone(),
                        5,
                        self.desktop.generation,
                        &cleanup,
                    )
                    .is_ok_and(|r| r["cancelled"] == true)
                {
                    if cancel.load(Ordering::Acquire) {
                        return Ok(PowerOutcome::Cancelled);
                    }
                    return Err(error);
                }
                if restart
                    && self
                        .target
                        .call("power.cancelWait", ids, 4, 0, &cleanup)
                        .is_ok_and(|r| r["waitingStopped"] == true)
                {
                    PowerOutcome::WaitStopped
                } else {
                    PowerOutcome::ReleaseUnconfirmed
                }
            }
        };
        if !matches!(
            outcome,
            PowerOutcome::Ready | PowerOutcome::ManualSignIn | PowerOutcome::Cancelled
        ) {
            self.target.forget()?;
        }
        Ok(outcome)
    }

    fn wait(
        &self,
        issued: Issued,
        cancel: &AtomicBool,
        report: &mut impl FnMut(PowerStage),
    ) -> io::Result<PowerOutcome> {
        report(PowerStage::Countdown(issued.countdown));
        pause_until(issued.countdown, cancel)?;
        let Some((ticket, deadline)) = issued.reconnect else {
            return Ok(PowerOutcome::ShutdownAccepted);
        };
        report(PowerStage::Waiting(deadline));
        let mut resumed = false;
        while Instant::now() < deadline {
            if cancel.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let check = if !resumed {
                self.target.call(
                    "power.resume",
                    json!({"ticket":ticket.as_str()}),
                    8,
                    0,
                    cancel,
                )
            } else {
                self.target
                    .call("session.heartbeat", json!({}), 5, 0, cancel)
            };
            match check {
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
                Ok(reply) if !resumed => {
                    if reply["resumed"] != true || reply["binaryMatched"] == false {
                        return Err(denied());
                    }
                    resumed = true;
                    if reply["signedOut"] == true {
                        report(PowerStage::SignIn);
                    }
                    continue;
                }
                Ok(reply) => {
                    checked_machine(&reply, Some(&self.machine))?;
                    let next = Desktop::parse(reply, false, binary()?)?;
                    if let Target::Viewer(session) = &self.target
                        && next.sign_in
                        && next.permits_input()
                        && next.report["session"]["startedUtc"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty())
                    {
                        let state = session.state();
                        state.require_owner()?;
                        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        let handoff = ManualReturn {
                            machine: self.machine.clone(),
                            generation: next.generation,
                            deadline,
                        };
                        *state.manual_return.lock().map_err(|_| denied())? = Some(handoff);
                        state.viewer.observe(&self.desktop, &next);
                        state.desktop.send_replace(next);
                        return Ok(PowerOutcome::ManualSignIn);
                    }
                    if !next.sign_in && next.ready {
                        next.require_tools()?;
                        report(PowerStage::Restoring);
                        if self.target.call(
                            "power.ready",
                            json!({}),
                            10,
                            next.generation,
                            cancel,
                        )?["ready"]
                            != true
                        {
                            return Err(denied());
                        }
                        if let Target::Viewer(session) = &self.target {
                            let state = session.state();
                            state.require_owner()?;
                            state.viewer.observe(&self.desktop, &next);
                            state.desktop.send_replace(next);
                        }
                        return Ok(PowerOutcome::Ready);
                    }
                }
            }
            pause_until(
                deadline.min(Instant::now() + Duration::from_secs(2)),
                cancel,
            )?;
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}

#[derive(Clone)]
pub(super) struct ManualReturn {
    machine: String,
    generation: i64,
    deadline: Instant,
}

impl ManualReturn {
    fn desktop_ready(&self, next: &Desktop, now: Instant) -> io::Result<bool> {
        if now >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        checked_machine(&next.report, Some(&self.machine))?;
        if !next.follows || next.generation < self.generation {
            return Err(denied());
        }
        if next.sign_in || !next.ready {
            return Ok(false);
        }
        next.require_tools()?;
        if next.generation == self.generation {
            return Err(denied());
        }
        Ok(true)
    }
}

impl State {
    pub(super) fn retry_manual_return(&self, error: &io::Error) -> bool {
        matches!(
            wire::remote_error_code(error),
            Some("sign_in_pending" | "input_blocked")
        ) && self.manual_return.lock().is_ok_and(|pending| {
            pending
                .as_ref()
                .is_some_and(|p| Instant::now() < p.deadline)
        })
    }

    // The heartbeat validates the session before publishing a new desktop.
    // Acknowledge only the user desktop on the same authenticated route.
    pub(super) async fn finish_manual_return(
        &self,
        next: &Desktop,
        pending: ManualReturn,
    ) -> io::Result<()> {
        self.require_owner()?;
        if !pending.desktop_ready(next, Instant::now())? {
            return Ok(());
        }
        let remaining = pending.deadline.saturating_duration_since(Instant::now());
        let result = timeout(remaining.min(Duration::from_secs(10)), async {
            let (mut client, _) = self.route.open(false).await?;
            self.require_owner()?;
            let mut request = self.request("power.ready", json!({}), 10)?;
            request.desktop_generation = next.generation;
            wire::send(&mut client, &request).await?;
            wire::reply(&mut client, &request.id).await
        })
        .await
        .map_err(expired)?;
        match result {
            Ok(data) if data["ready"] == true => {
                self.require_owner()?;
                self.manual_return.lock().map_err(|_| denied())?.take();
                Ok(())
            }
            Err(e) => Err(e),
            _ => Err(denied()),
        }
    }
}

fn pause_until(deadline: Instant, cancel: &AtomicBool) -> io::Result<()> {
    while !cancel.load(Ordering::Acquire) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(75)));
    }
    Err(io::ErrorKind::Interrupted.into())
}

struct Issued {
    countdown: Instant,
    reconnect: Option<(Zeroizing<String>, Instant)>,
}
impl Issued {
    fn parse(mut reply: Value, id: &str, action: &str) -> io::Result<Self> {
        let now = Instant::now();
        let ticket = match reply.get_mut("reconnectTicket").map(Value::take) {
            Some(Value::String(ticket)) => Some(Zeroizing::new(ticket)),
            _ => None,
        };
        let issued = &reply["issued"];
        if issued["accepted"] != true
            || issued["action"] != action
            || issued["operationId"] != id
            || issued["expectedReturn"] == "automatic_desktop"
        {
            return Err(denied());
        }
        let timestamp = |value: &Value| {
            OffsetDateTime::parse(value.as_str().ok_or_else(denied)?, &Rfc3339)
                .map_err(|_| invalid("Invalid power operation deadline."))
        };
        let server = timestamp(&issued["serverUtc"])?;
        let countdown = timestamp(&issued["countdownEndUtc"])? - server;
        if countdown.whole_milliseconds() > 10_000 {
            return Err(denied());
        }
        let countdown = now + Duration::try_from(countdown).unwrap_or_default();
        let reconnect = if action == "restart" {
            let expires = timestamp(&reply["reconnectExpiresUtc"])? - server;
            let ticket = ticket
                .filter(|t| !t.is_empty() && t.len() <= 4096)
                .ok_or_else(denied)?;
            let duration = Duration::try_from(expires).map_err(|_| denied())?;
            if duration > Duration::from_secs(3600) || now + duration <= countdown {
                return Err(denied());
            }
            Some((ticket, now + duration))
        } else {
            None
        };
        Ok(Self {
            countdown,
            reconnect,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manual_restart_handoff_keeps_input_scoped_to_the_current_desktop() {
        let now = Instant::now();
        let handoff = ManualReturn {
            machine: "Support-PC".into(),
            generation: 3,
            deadline: now + Duration::from_secs(60),
        };
        let binary = "A".repeat(64);
        let mut data = json!({
            "machine":"Support-PC","session":{"connected":true,"ready":true,"startedUtc":"boot-2"},
            "desktopGeneration":3,"followDesktop":true,"signedOut":true,"desktopReady":true,
            "screenShareOnly":true,"controllerBinarySha256":binary,"inputAllowed":true
        });
        let sign_in = Desktop::parse(data.clone(), false, &binary).unwrap();
        assert!(sign_in.permits_input());
        assert!(sign_in.require_tools().is_err());
        assert!(!handoff.desktop_ready(&sign_in, now).unwrap());
        data["desktopReady"] = false.into();
        data["signedOut"] = false.into();
        data["screenShareOnly"] = false.into();
        let parse = |v: &Value| Desktop::parse(v.clone(), false, &binary).unwrap();
        assert!(!handoff.desktop_ready(&parse(&data), now).unwrap());
        data["desktopReady"] = true.into();
        assert!(handoff.desktop_ready(&parse(&data), now).is_err());
        data["desktopGeneration"] = 4.into();
        let user = parse(&data);
        assert!(sign_in.same_session(&user) && !sign_in.same(&user));
        assert!(handoff.desktop_ready(&user, now).unwrap());
        assert!(handoff.desktop_ready(&user, handoff.deadline).is_err());
        data["machine"] = "Other-PC".into();
        assert!(handoff.desktop_ready(&parse(&data), now).is_err());
    }

    #[test]
    fn only_a_matching_bounded_receipt_can_start_a_wait() {
        let mut receipt = json!({"issued":{"accepted":true,"action":"restart","operationId":"fixture",
            "serverUtc":"2026-03-01T04:00:00Z","countdownEndUtc":"2026-03-01T04:00:10Z"},
            "reconnectTicket":"fixture","reconnectExpiresUtc":"2026-03-01T04:30:00Z"});
        assert!(Issued::parse(receipt.clone(), "fixture", "restart").is_ok());
        assert!(Issued::parse(receipt.clone(), "changed", "restart").is_err());
        assert!(Issued::parse(receipt.clone(), "fixture", "shutdown").is_err());
        receipt["reconnectExpiresUtc"] = json!("2026-03-01T06:00:00Z");
        assert!(Issued::parse(receipt, "fixture", "restart").is_err());
        assert!(checked_machine(&json!({"machine":"one"}), Some("two")).is_err());
        assert!(
            pause_until(
                Instant::now() + Duration::from_secs(60),
                &AtomicBool::new(true)
            )
            .is_err()
        );
    }
}
