//! One authenticated request at a time on each ordered channel. A live TLS
//! connection never substitutes for the current user's receiving permission.
use super::*;
use crate::{
    identity,
    receiver::operation::{Handler, classify},
};
use rand_core::{OsRng, RngCore};
use rd_controller::{
    pairing::{Exchange, PROTOCOL},
    wire,
};
use rd_update_job::{digest, digest_id};
use zeroize::Zeroizing;

fn wants_lock(op: &str, args: &Value) -> bool {
    op == "screen.lock"
        || matches!(op, "session.disconnect" | "session.end") && args["lockScreen"] == true
}

// LockWorkStation queues a request. Only an explicit locked state on the
// original console confirms it. Losing access to the console is ambiguous.
#[cfg(not(test))]
async fn lock_console(current: impl Fn() -> bool) -> bool {
    use rd_support_service::wts::{rd_console_active, rd_console_locked};
    let Some(id) = rd_local_api::trial::console() else {
        return false;
    };
    if !current() || unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() } == 0 {
        return false;
    }
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if rd_console_active() != id {
            return false;
        }
        if rd_console_locked(id as i32) == 1 {
            return true;
        }
    }
    false
}

pub(super) fn reply(id: &str, data: Value) -> Value {
    json!({"id":id,"ok":true,"data":data})
}
pub(super) fn failed(id: &str, error: &str, message: &str) -> Value {
    json!({"id":id,"ok":false,"error":error,"message":message})
}
pub(super) fn hash(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .filter(|v| digest_id(v))
        .ok_or_else(|| DENIED.into())
}
pub(super) fn text<'a>(item: &'a Value, name: &str, limit: usize) -> io::Result<&'a str> {
    item[name]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= limit && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| INVALID.into())
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    id: &str,
    mut participant: Exchange,
    first: Value,
) -> io::Result<Exchange> {
    let own = participant.round(1)?;
    participant.receive(1, first)?;
    wire::send(stream, &reply(id, own)).await?;
    for round in [2, 3] {
        let own = participant.round(round)?;
        participant.receive(round, wire::read(stream).await?)?;
        wire::send(stream, &own).await?;
    }
    let proof = wire::read(stream).await?;
    participant.verify(hash(&proof["proof"])?, "")?;
    Ok(participant)
}

impl Live {
    async fn pair<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: &mut S,
        peer: tls::Controller,
        request: &Value,
        id: &str,
    ) -> io::Result<()> {
        let Ok(_exclusive) = self.pairing.try_acquire() else {
            return wire::send(
                stream,
                &failed(id, "session_busy", "Another pairing attempt is active."),
            )
            .await;
        };
        let args = &request["args"];
        let binary = hash(&args["binarySha256"])?;
        if args["protocol"] != PROTOCOL
            || request["binarySha256"] != binary
            || request["token"] != ""
            || !peer.allows("pair.v2")
            || !self.permitted()
            || !active_user()
            || args.get("consoleChangeId").is_some_and(|s| s != "")
        {
            return Err(DENIED.into());
        }
        let code = {
            let mut state = self.state();
            if state.grant.is_some() {
                None
            } else {
                Some(Zeroizing::new(
                    state.gate.reserve(utc()).ok_or(DENIED)?.to_owned(),
                ))
            }
        };
        let Some(code) = code else {
            return wire::send(
                stream,
                &failed(id, "session_busy", "The device is already in use."),
            )
            .await;
        };
        let (secret, controller) = if let Some(profile) = &self.private {
            let ticket = hash(&args["ticket"])?;
            let authorized = profile.accept(ticket, peer.mobile()).await?;
            (ticket, Some(authorized))
        } else {
            if !args["ticket"].is_null() || peer.mobile().is_some() {
                return Err(DENIED.into());
            }
            (&**code, None)
        };
        let participant = Exchange::new(true, secret, &self.fingerprint, binary)?;
        let participant = exchange(stream, id, participant, args["round"].clone()).await?;
        if !active_user() || !self.permitted() || !peer.allows("pair.v2") {
            return Err(DENIED.into());
        }
        let mut bytes = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(bytes.as_mut())
            .map_err(|_| io::ErrorKind::Other)?;
        let token = Zeroizing::new(digest(&bytes[..])?);
        let token_hash = digest(token.as_bytes())?;
        let proof = participant.proof(&token)?;
        let own = rd_controller::executable_hash()?;
        let started = {
            let mut state = self.state();
            if !self.running() || state.grant.is_some() || !state.gate.complete(utc(), &code) {
                return Err(DENIED.into());
            }
            let lease = AccessLease::new(self.now() / 10000);
            state.grant = Some(Grant {
                token_hash,
                binary: binary.into(),
                peer,
                controller,
                lease,
                running: Arc::default(),
                synchronized: false,
                restart: None,
                clipboard: clipboard::Clipboard::default(),
                files: Arc::default(),
            });
            state.paired(self.now(), binary == own)
        };
        let result = wire::send(
            stream,
            &reply(id, json!({"token":token.as_str(),"proof":proof})),
        )
        .await;
        if result.is_err() {
            let _ = self.end(started);
        }
        result
    }

    fn authenticate(
        &self,
        request: &Value,
        op: &str,
        peer: &tls::Controller,
        epoch: u64,
    ) -> io::Result<i64> {
        let token = hash(&request["token"])?;
        let binary = hash(&request["binarySha256"])?;
        if !self.permitted()
            || !peer.allows(op)
            || request.get("signInDesktop").is_some_and(|s| s != false)
        {
            return Err(DENIED.into());
        }
        match desktop_access() {
            DesktopAccess::Ready => {}
            DesktopAccess::Unavailable => return Err(DENIED.into()),
            DesktopAccess::Interrupted => {
                self.interrupt();
                return Err(io::ErrorKind::Interrupted.into());
            }
        }
        let mut state = self.state();
        // Old channels may have queued data when the local prompt appeared.
        // Resume only from a new, authenticated session check.
        if *self.epoch.borrow() != epoch
            || state.session.interrupted.is_some()
                && !matches!(
                    op,
                    "session.heartbeat" | "status" | "session.end" | "revoke"
                )
        {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let now = self.now();

        let grant = state.grant.as_mut().ok_or(DENIED)?;
        if grant.peer != *peer
            || self.private.is_some()
                && (grant.controller.is_none() || !grant.lease.valid(now / 10000))
        {
            return Err(DENIED.into());
        }
        let generation = match request.get("desktopGeneration") {
            None => 0,
            Some(v) => v.as_i64().ok_or(INVALID)?,
        };
        if generation != 0
            || self.screen_only && !classify(op).screen_scope()
            || peer.mobile().is_some() && self.private.is_none()
            || !identity::grant(&grant.token_hash, token, &grant.binary, binary)
            || !state.session.touch(now)
        {
            return Err(DENIED.into());
        }
        Ok(state.session.started)
    }

    fn authorized(&self, started: i64, peer: &tls::Controller, op: &str) -> bool {
        if !self.permitted() || !active_user() || !peer.allows(op) {
            return false;
        }
        let mut state = self.state();
        let now = self.now();
        state.session.started == started
            && state.session.phase(now) == Phase::Connected
            && state.grant.as_mut().is_some_and(|g| {
                g.peer == *peer
                    && (self.private.is_none()
                        || g.controller.is_some() && g.lease.valid(now / 10000))
            })
    }

    fn report(&self, started: i64, heartbeat: Option<bool>) -> io::Result<Value> {
        let visible = !self.screen_only && rd_local_api::trial::active_user();
        let standard = visible && crate::user_context::standard_sid().is_some();
        let admin = heartbeat.is_some() && standard && rd_support_service::interactive_admin();
        let mut state = self.state();
        if started != state.session.started || state.session.phase(self.now()) != Phase::Connected {
            return Err(DENIED.into());
        }
        let grant = state.grant.as_ref().ok_or(DENIED)?;
        if rd_desktop::windows_ending() {
            return Ok(json!({"shuttingDown":true,"error":"device_shutting_down"}));
        }
        let machine = rd_local_api::machine_name()?;
        let Some(persistent) = heartbeat else {
            if self.screen_only {
                return Ok(
                    json!({"machine":machine,"screenShareOnly":true,"elevated":false,
                    "signedOut":false,"display":null,"clock":null}),
                );
            }
            let mut data = json!({"machine":machine,"version":env!("CARGO_PKG_VERSION"),
                "sessionId":rd_local_api::trial::console(),"processId":std::process::id(),
                "signedOut":false,"agentBinarySha256":rd_controller::executable_hash()?});
            if standard {
                data["os"] = crate::resources::os().into();
                data["user"] = std::env::var("USERNAME").unwrap_or_default().into();
                data["elevated"] = false.into();
                if grant.peer.allows("files") {
                    data["workspace"] = json!(self.root.join("workspace"));
                }
            }
            return Ok(data);
        };
        Ok(
            json!({"machine":machine,"session":state.snapshot()?,"persistent":persistent,
            "desktopGeneration":0,"desktopReady":true,"signedOut":false,"console":null,
            "followDesktop":false,"screenShareOnly":self.screen_only,
            "inputAllowed":true,"userCommands":false,"clipboardAvailable":visible && grant.peer.allows("clipboard.begin"),
            "powerAvailable":admin && self.private.is_some() && self.registered && state.session.matched
                && grant.controller.is_some() && grant.peer.mobile().is_none(),
            "restartOnly":true,"maintenanceAvailable":admin && self.private.is_some() && grant.peer.allows("maintenance.verifyRD"),
            "maintenanceCommandsAvailable":false,"debugAvailable":false,"automaticWanAvailable":false,
            "applicationControlAvailable":false,"scriptedInputAvailable":false,
            "filesAvailable":standard && grant.peer.allows("files"),
            "canLockScreen":rd_local_api::trial::console().is_some() && grant.peer.allows("screen.lock"),
            "agentBinarySha256":rd_controller::executable_hash()?,
            "controllerBinarySha256":grant.binary,"binaryMatched":state.session.matched,
            "processId":std::process::id(),
            "maintenance":maintenance::installation_status(admin,None,self.registered)}),
        )
    }

    pub(super) async fn requests<S: AsyncRead + AsyncWrite + Unpin + Send>(
        self: &Arc<Self>,
        stream: &mut S,
        peer: tls::Controller,
    ) -> io::Result<()> {
        let mut bound = None;
        let mut input_scope = None;
        let epoch = *self.epoch.borrow();
        let mut timeout_secs = 10;
        loop {
            let request =
                limited(timeout(Duration::from_secs(timeout_secs), wire::read(stream)).await)?;
            let id = text(&request, "id", 128)?;
            let op = text(&request, "operation", 128)?;
            let args = &request["args"];
            let handler = classify(op);
            // Android can leave on its persistent heartbeat socket. Never
            // accept a different operation on an input or stream channel.
            if bound == Some(Handler::Heartbeat)
                && matches!(op, "session.disconnect" | "session.end" | "screen.lock")
            {
                bound = None;
            } else if bound.is_some_and(|expected| expected != handler) {
                return Err(DENIED.into());
            }
            if handler == Handler::Admin {
                return self.admin(stream, &peer, &request, id, op).await;
            }
            if handler == Handler::Pair {
                return limited(
                    timeout(
                        Duration::from_secs(30),
                        self.pair(stream, peer, &request, id),
                    )
                    .await,
                );
            }
            let started = match self.authenticate(&request, op, &peer, epoch) {
                Ok(started) => started,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                Err(_) => {
                    return wire::send(
                        stream,
                        &failed(id, "access_denied", "The support grant is no longer valid."),
                    )
                    .await;
                }
            };
            let job = if matches!(
                handler,
                Handler::Diagnostics
                    | Handler::Candidates
                    | Handler::Files
                    | Handler::Stream
                    | Handler::Maintenance
                    | Handler::Confirm
            ) {
                if !rd_local_api::uuid(id) {
                    return wire::send(
                        stream,
                        &failed(id, "invalid_id", "Request id must be a UUID."),
                    )
                    .await;
                }
                let seconds = request["timeoutSeconds"].as_i64().unwrap_or(300);
                let limit = match op {
                    "screen.stream" => seconds,
                    // Bulk transfers have their own progress and idle deadlines.
                    "file.upload" | "file.download" => 43_200,
                    _ => seconds.min(300),
                };
                let Some(job) = self.running_jobs(started)?.begin(id, limit) else {
                    return wire::send(
                        stream,
                        &failed(id, "id_conflict", "Request already running."),
                    )
                    .await;
                };
                Some(job)
            } else {
                None
            };
            let pending = job.as_ref().map(running::Job::permit);
            let allowed = move || pending.as_ref().is_none_or(|f| f());
            let current = || allowed() && self.authorized(started, &peer, op);
            let start = time::OffsetDateTime::now_utc();
            let lock = wants_lock(op, args);
            if lock && (!peer.allows("screen.lock") || !self.confirm_lock(current).await) {
                let response = failed(
                    id,
                    "lock_failed",
                    "Windows could not confirm the screen was locked.",
                );
                let _ = self.history.record(&self.root, &request, start, &response);
                return wire::send(stream, &response).await;
            }
            let result = match handler {
                Handler::Lock => Ok(json!({"lockRequested":true})),
                Handler::Restart
                    if self.private.is_some()
                        && self.registered
                        && !self.screen_only
                        && peer.mobile().is_none() =>
                {
                    self.restart_request(started, op, args, current)
                }
                Handler::Cancel => {
                    let target = text(args, "id", 128)?;
                    self.running_jobs(started)?.cancel(target);
                    Ok(json!({"cancellationRequested":true}))
                }
                Handler::Heartbeat => {
                    let persistent = bound == Some(Handler::Heartbeat) || args["keepAlive"] == true;
                    if persistent {
                        bound = Some(Handler::Heartbeat);
                        timeout_secs = 15;
                    }
                    if persistent && args["interactive"] == true && !rd_desktop::windows_ending() {
                        Ok(json!({"ready":true}))
                    } else {
                        self.report(started, Some(persistent))
                    }
                }
                Handler::Status => self.report(started, None),
                Handler::Disconnect => {
                    let mut state = self.state();
                    if state.session.started != started {
                        return Err(DENIED.into());
                    }
                    if let Some(grant) = &state.grant {
                        grant.clipboard.pause();
                    }
                    state.session.disconnect(self.now());
                    Ok(json!({"session":state.snapshot()?,"lockRequested":lock}))
                }
                Handler::End => {
                    // Acknowledge before invalidating other channels. The same
                    // session must still own the grant when cancellation runs.
                    let response = reply(id, json!({"ended":true,"lockRequested":lock}));
                    let sent = timeout(Duration::from_secs(2), wire::send(stream, &response)).await;
                    let _ = self.end(started);
                    let _ = self.history.record(&self.root, &request, start, &response);
                    return limited(sent);
                }
                Handler::Refresh => {
                    screen::refresh();
                    Ok(json!({"requested":true}))
                }
                Handler::InputOpen if input_scope.is_none() => {
                    input_scope = Some(screen::input_scope()?);
                    bound = Some(Handler::Input);
                    timeout_secs = 43_200;
                    Ok(json!({"ready":true,"inputBatches":false}))
                }
                Handler::Input if bound == Some(Handler::Input) && input_scope.is_some() => {
                    screen::input(args, current)
                }
                Handler::Monitors => screen::monitors(current),
                Handler::Screenshot => screen::screenshot(args, current),
                Handler::Clipboard if !self.screen_only => {
                    let binding = self.clipboard(started)?;
                    let live = self.clone();
                    let peer = peer.clone();
                    let operation = op.to_owned();
                    binding
                        .call(op, args, move || {
                            live.authorized(started, &peer, &operation)
                        })
                        .await
                }
                Handler::Candidates if !self.network || self.screen_only => {
                    Ok(json!({"candidates":[],"wan":null}))
                }
                Handler::Files if !self.screen_only => {
                    let valid = || {
                        current()
                            && rd_local_api::trial::active_user()
                            && (!op.starts_with("shell.") || peer.allows("ui.input"))
                    };
                    let result = async {
                        if !valid() {
                            return Err(DENIED.into());
                        }
                        let store = {
                            let state = self.state();
                            if state.session.started != started {
                                return Err(DENIED.into());
                            }
                            state.grant.as_ref().ok_or(DENIED)?.files.clone()
                        };
                        if store.get().is_none() {
                            let _ = store.set(files::Files::new(&self.root)?);
                        }
                        store
                            .get()
                            .ok_or(DENIED)?
                            .handle(stream, &request, valid)
                            .await
                    }
                    .await;
                    let _ = self.history.record(
                        &self.root,
                        &request,
                        start,
                        result.as_ref().unwrap_or(&json!({"ok":false})),
                    );
                    return result.map(drop);
                }
                Handler::Confirm if !self.screen_only && peer.mobile().is_none() => {
                    self.confirm(started, &peer, op, args, allowed).await
                }
                Handler::Maintenance
                    if !self.screen_only
                        && peer.mobile().is_none()
                        && (matches!(
                            op,
                            "maintenance.status" | "update.snapshot" | "update.status"
                        ) || op == "maintenance.verifyRD" && self.private.is_some()) =>
                {
                    let live = self.clone();
                    let peer = peer.clone();
                    let operation = op.to_owned();
                    let args = args.clone();
                    let binary = hash(&request["binarySha256"])?.to_owned();
                    let mut data = tokio::task::spawn_blocking(move || {
                        maintenance::read(&live.root, &operation, &args, Some(&binary), || {
                            allowed() && live.authorized(started, &peer, &operation)
                        })
                    })
                    .await
                    .map_err(io::Error::other)?;
                    if op == "update.snapshot"
                        && let Ok(snapshot) = &mut data
                        && snapshot.get("controllerSynchronized").is_some()
                    {
                        let state = self.state();
                        if state.session.started != started {
                            return Err(DENIED.into());
                        }
                        snapshot["controllerSynchronized"] =
                            state.grant.as_ref().is_some_and(|g| g.synchronized).into();
                    }
                    data
                }
                Handler::Diagnostics
                    if peer.mobile().is_some()
                        && op == "process.info"
                        && args
                            .as_object()
                            .is_some_and(|v| v.keys().any(|k| k != "pid")) =>
                {
                    Err(io::ErrorKind::Unsupported.into())
                }
                Handler::Diagnostics | Handler::Candidates => {
                    let live = self.clone();
                    let peer = peer.clone();
                    let operation = op.to_owned();
                    let args = args.clone();
                    tokio::task::spawn_blocking(move || {
                        diagnostics::read(&live.root, &operation, &args, || {
                            allowed() && live.authorized(started, &peer, &operation)
                        })
                    })
                    .await
                    .map_err(io::Error::other)?
                }
                Handler::Stream => {
                    let seconds = request["timeoutSeconds"]
                        .as_i64()
                        .unwrap_or(300)
                        .clamp(1, 43200);
                    let live = self.clone();
                    let result = limited(
                        timeout(
                            Duration::from_secs(seconds as u64),
                            screen::stream(stream, &request, move || {
                                allowed() && live.authorized(started, &peer, "screen.stream")
                            }),
                        )
                        .await,
                    );
                    if let Ok(binding) = self.clipboard(started) {
                        binding.pause();
                    }
                    let _ = self.history.record(
                        &self.root,
                        &request,
                        start,
                        &json!({"ok":result.is_ok()}),
                    );
                    return result;
                }
                _ => Err(io::Error::from(io::ErrorKind::Unsupported)),
            };
            let success = result.is_ok();
            let response = match result {
                Ok(data) => reply(id, data),
                Err(e)
                    if op == "update.status"
                        && let Some((code, message)) = maintenance::status_error(&e) =>
                {
                    failed(id, code, message)
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
                    ) =>
                {
                    failed(
                        id,
                        "cancelled_or_timeout",
                        "Operation cancelled or its deadline expired.",
                    )
                }
                Err(e)
                    if matches!(op, "update.confirm" | "platform.ensureCurrent")
                        && e.kind() == io::ErrorKind::InvalidData =>
                {
                    failed(
                        id,
                        "binary_mismatch",
                        "The signed Windows releases do not match.",
                    )
                }
                Err(e)
                    if matches!(op, "update.confirm" | "platform.ensureCurrent")
                        && e.kind() == io::ErrorKind::Unsupported =>
                {
                    failed(
                        id,
                        "protected_update_required",
                        "The installed service requires a local update.",
                    )
                }
                Err(e) if e.kind() == io::ErrorKind::Unsupported => failed(
                    id,
                    "unsupported",
                    "This operation is unavailable on the active desktop.",
                ),
                Err(_) => failed(
                    id,
                    "operation_failed",
                    "The user operation could not be completed.",
                ),
            };
            let _ = self.history.record(&self.root, &request, start, &response);
            limited(timeout(Duration::from_secs(10), wire::send(stream, &response)).await)?;
            if bound.is_none() || !success && bound != Some(Handler::Input) {
                return Ok(());
            }
        }
    }

    async fn confirm_lock(&self, current: impl Fn() -> bool) -> bool {
        #[cfg(test)]
        return current() && self.simulated_lock.load(Ordering::Acquire);
        #[cfg(not(test))]
        lock_console(current).await
    }

    fn running_jobs(&self, started: i64) -> io::Result<Arc<running::Running>> {
        let state = self.state();
        if state.session.started != started {
            return Err(DENIED.into());
        }
        Ok(state.grant.as_ref().ok_or(DENIED)?.running.clone())
    }

    async fn confirm(
        self: &Arc<Self>,
        started: i64,
        peer: &tls::Controller,
        op: &str,
        args: &Value,
        allowed: impl Fn() -> bool + Clone + Send + 'static,
    ) -> io::Result<Value> {
        let binary = {
            let mut state = self.state();
            if state.session.started != started || !state.session.matched {
                return Err(INVALID.into());
            }
            let grant = state.grant.as_mut().ok_or(DENIED)?;
            if op == "platform.ensureCurrent" && !grant.synchronized {
                return Err(DENIED.into());
            }
            grant.synchronized = false;
            grant.binary.clone()
        };
        let live = self.clone();
        let requester = peer.clone();
        let operation = op.to_owned();
        let args = args.clone();
        let active = allowed.clone();
        let result = tokio::task::spawn_blocking(move || {
            maintenance::confirm(&live.root, &operation, &args, &binary, || {
                active() && live.authorized(started, &requester, &operation)
            })
        })
        .await
        .map_err(io::Error::other)??;
        if !allowed() || !self.authorized(started, peer, op) {
            return Err(DENIED.into());
        }
        let mut state = self.state();
        if state.session.started != started {
            return Err(DENIED.into());
        }
        state.grant.as_mut().ok_or(DENIED)?.synchronized = true;
        Ok(result)
    }

    fn clipboard(&self, started: i64) -> io::Result<clipboard::Clipboard> {
        let state = self.state();
        if self.screen_only || state.session.started != started {
            return Err(DENIED.into());
        }
        Ok(state.grant.as_ref().ok_or(DENIED)?.clipboard.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screen_lock_requires_an_explicit_operation_or_boolean_end_option() {
        assert_eq!(classify("screen.lock"), Handler::Lock);
        assert!(wants_lock("screen.lock", &json!({})));
        for op in ["session.disconnect", "session.end"] {
            assert!(wants_lock(op, &json!({"lockScreen":true})));
            assert!(!wants_lock(op, &json!({"lockScreen":"true"})));
            assert!(!wants_lock(op, &json!({})));
        }
        for op in ["revoke", "status", "screen.refresh"] {
            assert!(!wants_lock(op, &json!({"lockScreen":true})));
        }
    }
    #[tokio::test]
    #[ignore = "requires an unlocked Windows console and the test user's DPAPI"]
    async fn isolated_grant_reconnects_then_rejects_reuse() -> io::Result<()> {
        // Exercise the post-TLS protocol on an in-memory stream. No listener,
        // enrolled account, service, screen or input device participates.
        let directory = tempfile::tempdir()?;
        let live = Live::open(directory.path(), None, false, false)?;
        let binary = rd_controller::executable_hash()?;
        let status = live.status();
        let code = status["pairingCode"].as_str().ok_or(INVALID)?;
        let (mut client, mut receiver) = tokio::io::duplex(8192);
        let pair = async {
            let mut proof = Exchange::new(false, code, &live.fingerprint, binary)?;
            let first = wire::Request::new(
                "pair.v2",
                "",
                binary,
                json!({
                    "protocol":PROTOCOL,"binarySha256":binary,"ticket":null,"round":proof.round(1)?
                }),
                30,
            );
            wire::send(&mut client, &first).await?;
            proof.receive(1, wire::reply(&mut client, &first.id).await?)?;
            for round in [2, 3] {
                wire::send(&mut client, &proof.round(round)?).await?;
                proof.receive(round, wire::read(&mut client).await?)?;
            }
            wire::send(&mut client, &json!({"proof":proof.proof("")?})).await?;
            let grant = wire::reply(&mut client, &first.id).await?;
            let token = hash(&grant["token"])?;
            proof.verify(hash(&grant["proof"])?, token)?;
            Ok::<_, io::Error>(Zeroizing::new(token.to_owned()))
        };
        let (token, ()) =
            tokio::try_join!(pair, live.requests(&mut receiver, tls::Controller::Windows))?;
        assert!(live.status()["pairingCode"].is_null());
        let started = live.state().session.started;
        assert_eq!(
            session_timestamp(TICKS_AT_UNIX_EPOCH + 1)?,
            "1970-01-01T00:00:00.0000001+00:00"
        );
        let (mut probe, mut socket) = tokio::io::duplex(8192);
        let quick = async {
            for args in [json!({"keepAlive":true}), json!({"interactive":true})] {
                let call = wire::Request::new("session.heartbeat", &token, binary, args.clone(), 5);
                wire::send(&mut probe, &call).await?;
                let data = wire::reply(&mut probe, &call.id).await?;
                if args["interactive"] == true {
                    assert_eq!(data, json!({"ready":true}));
                } else {
                    assert_eq!(data["persistent"], true);
                }
            }
            Ok::<_, io::Error>(())
        };
        tokio::select! {
            result = quick => result?,
            result = live.requests(&mut socket, tls::Controller::Windows) =>
                panic!("heartbeat channel ended early: {result:?}"),
        }
        let work = rd_desktop_cli::request_id()?;
        let job = live.running_jobs(started)?.begin(&work, 30).unwrap();
        let active = job.permit();
        assert!(live.running_jobs(started - 1).is_err());
        let request_with = |op: &'static str, supplied: String, args: Value| {
            let live = live.clone();
            async move {
                let (mut client, mut server) = tokio::io::duplex(8192);
                let call = wire::Request::new(op, &supplied, binary, args, 5);
                let run = async {
                    wire::send(&mut client, &call).await?;
                    wire::raw_reply(&mut client, &call.id).await
                };
                let (reply, ()) =
                    tokio::try_join!(run, live.requests(&mut server, tls::Controller::Windows))?;
                Ok::<_, io::Error>(reply)
            }
        };
        let request = |op, supplied| {
            let args = if op == "cancel" {
                json!({"id":work})
            } else {
                json!({})
            };
            request_with(op, supplied, args)
        };
        assert_eq!(request("screen.lock", "0".repeat(64)).await?["ok"], false);
        // A paired invitation alone cannot authorize a Windows restart.
        for op in ["power.preflight", "power.restartConfirmed"] {
            assert_eq!(request(op, token.to_string()).await?["ok"], false);
        }
        let failed_end =
            request_with("session.end", token.to_string(), json!({"lockScreen":true})).await?;
        assert_eq!(failed_end["error"], "lock_failed");
        assert_eq!(live.status()["connected"], true);
        live.simulated_lock.store(true, Ordering::Release);
        assert_eq!(
            request("screen.lock", token.to_string()).await?["data"]["lockRequested"],
            true
        );
        assert_eq!(request("status", "0".repeat(64)).await?["ok"], false);
        let status = request("status", token.to_string()).await?;
        assert_eq!(status["data"]["version"], env!("CARGO_PKG_VERSION"));
        assert!(status["data"].get("session").is_none());
        assert_eq!(
            request("screen.refresh", token.to_string()).await?["data"],
            json!({"requested":true})
        );
        assert_eq!(request("cancel", "0".repeat(64)).await?["ok"], false);
        assert!(active());
        assert_eq!(
            request("cancel", token.to_string()).await?["data"]["cancellationRequested"],
            true
        );
        assert!(!active());
        drop(job);
        let leave = async {
            let heartbeat = wire::Request::new("session.heartbeat", &token, binary,
                json!({"keepAlive":true}), 5);
            wire::send(&mut probe, &heartbeat).await?;
            let status = wire::reply(&mut probe, &heartbeat.id).await?;
            assert_eq!(status["persistent"], true);
            assert_eq!(status["canLockScreen"], true);
            let leave = wire::Request::new("session.disconnect", &token, binary,
                json!({"lockScreen":true}), 5);
            wire::send(&mut probe, &leave).await?;
            wire::raw_reply(&mut probe, &leave.id).await
        };
        let (disconnect, ()) = tokio::try_join!(
            leave,
            live.requests(&mut socket, tls::Controller::Windows)
        )?;
        assert_eq!(disconnect["data"]["lockRequested"], true);
        assert_eq!(disconnect["ok"], true);
        let reconnecting = live.status();
        let session = &disconnect["data"]["session"];
        assert_eq!(session["state"], "reconnecting");
        assert_eq!(session["ready"], false);
        assert_eq!(
            session["disconnectDeadlineUtc"],
            reconnecting["disconnectDeadlineUtc"]
        );
        assert_eq!(reconnecting["connected"], false);
        assert_eq!(reconnecting["mobileController"], false);
        assert_eq!(reconnecting["startedUtc"], session_timestamp(started)?);
        assert!(reconnecting["disconnectDeadlineUtc"].is_string());
        assert_eq!(
            live.status()["disconnectDeadlineUtc"],
            reconnecting["disconnectDeadlineUtc"]
        );
        let heartbeat = request("session.heartbeat", token.to_string()).await?;
        assert_eq!(heartbeat["data"]["powerAvailable"], false);
        assert_eq!(
            heartbeat["data"]["session"]["startedUtc"],
            reconnecting["startedUtc"]
        );
        assert_eq!(heartbeat["data"]["session"]["mobileController"], false);
        assert_eq!(heartbeat["data"]["maintenance"]["active"], false);
        assert!(heartbeat["data"]["maintenance"]["inputReady"].is_boolean());
        assert!(heartbeat["data"]["maintenance"]["message"].is_string());
        assert!(live.status()["disconnectDeadlineUtc"].is_null());
        assert_eq!(heartbeat["data"]["session"]["connected"], true);
        assert_eq!(heartbeat["data"]["binaryMatched"], true);
        let old_epoch = *live.epoch.borrow();
        let job = live.running_jobs(started)?.begin(&work, 30).unwrap();
        live.interrupt();
        assert!(!job.permit()());
        assert_eq!(live.status()["connected"], false);
        let check = json!({"binarySha256":binary,"token":token.as_str()});
        assert_eq!(
            live.authenticate(&check, "status", &tls::Controller::Windows, old_epoch)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            request("session.heartbeat", token.to_string()).await?["ok"],
            true
        );
        assert_eq!(live.state().session.started, started);
        assert!(!job.permit()());
        for field in [
            "userCommands",
            "maintenanceCommandsAvailable",
            "debugAvailable",
            "automaticWanAvailable",
            "applicationControlAvailable",
            "scriptedInputAvailable",
        ] {
            assert_eq!(heartbeat["data"][field], false);
        }
        assert_eq!(
            request("session.end", token.to_string()).await?["data"],
            json!({"ended":true,"lockRequested":false})
        );
        assert_eq!(request("status", token.to_string()).await?["ok"], false);
        let ended = live.status();
        assert_eq!(ended["paired"], false);
        for key in ["startedUtc", "disconnectDeadlineUtc", "mobileController"] {
            assert!(ended[key].is_null());
        }
        assert!(ended["pairingCode"].is_string());
        Ok(())
    }

    #[tokio::test]
    async fn handshake_speaks_the_existing_controller_protocol_without_publishing_a_secret()
    -> io::Result<()> {
        let (mut client, mut receiver) = tokio::io::duplex(8192);
        let fingerprint = "C".repeat(64);
        let binary = "D".repeat(64);
        let mut controller = Exchange::new(false, "123456", &fingerprint, &binary)?;
        let first = controller.round(1)?;
        let server = Exchange::new(true, "123456", &fingerprint, &binary)?;
        let registered = async {
            let participant = exchange(&mut receiver, "id", server, first).await?;
            wire::send(
                &mut receiver,
                &json!({"proof":participant.proof("sample")?}),
            )
            .await
        };
        let request = async {
            controller.receive(1, wire::reply(&mut client, "id").await?)?;
            for round in [2, 3] {
                wire::send(&mut client, &controller.round(round)?).await?;
                controller.receive(round, wire::read(&mut client).await?)?;
            }
            wire::send(&mut client, &json!({"proof":controller.proof("")?})).await?;
            let reply = wire::read(&mut client).await?;
            controller.verify(hash(&reply["proof"])?, "sample")
        };
        tokio::try_join!(registered, request)?;
        Ok(())
    }
}
