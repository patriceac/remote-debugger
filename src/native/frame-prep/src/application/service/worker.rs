//! Ownership for the existing session-zero network worker and one registered
//! interactive receiver. The broker supplies every executable and argument.
use super::{Caller, DENIED, INVALID, Platform, State, Value, broker, json};
use rd_update_job::{legacy, service};
use std::{
    io,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::ERROR_FILE_NOT_FOUND,
        System::{
            Registry::*,
            Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
        },
    },
    core::w,
};

pub(super) struct Network {
    owner: Caller,
    process: Child,
    starting: Option<Instant>,
}

impl Network {
    pub fn live(&mut self) -> bool {
        self.process.try_wait().is_ok_and(|exit| exit.is_none())
            && self.starting.is_none_or(|until| Instant::now() < until)
    }
}

fn stop_child(process: &mut Child) {
    // This is the child handle created here, never a requested PID. The SCM
    // stop path must stay bounded even if a driver delays process teardown.
    if process.try_wait().is_ok_and(|exit| exit.is_none()) && process.kill().is_ok() {
        unsafe {
            WaitForSingleObject(process.as_raw_handle(), 1500);
        }
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        stop_child(&mut self.process);
    }
}

pub(super) fn alive(caller: &Caller) -> bool {
    legacy::process_start(caller.pid).is_ok_and(|start| start == Some(caller.ticks))
}

pub(super) struct Desktop {
    owner: Caller,
    transport: Value,
}

fn approved(data: &[u8]) -> bool {
    matches!(data, [2 | 6, 0, 0, 0, ..])
}

fn startup_allowed(sid: &str) -> bool {
    let path = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
    let query = |key: HKEY, path: &str| {
        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut bytes = [0u8; 64];
        let mut size = bytes.len() as u32;
        let result = unsafe {
            RegGetValueW(
                key,
                path.as_ptr(),
                w!("Remote Debugger.lnk"),
                RRF_RT_REG_BINARY,
                std::ptr::null_mut(),
                bytes.as_mut_ptr().cast(),
                &mut size,
            )
        };
        result == ERROR_FILE_NOT_FOUND || result == 0 && approved(&bytes[..size as usize])
    };
    // A user hive that hasn't loaded yet is not an implicit startup approval.
    let sid: Vec<u16> = sid.encode_utf16().chain([0]).collect();
    let mut hive = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_USERS, sid.as_ptr(), 0, KEY_QUERY_VALUE, &mut hive) } != 0 {
        return false;
    }
    let allowed = query(hive, path);
    unsafe {
        RegCloseKey(hive);
    }
    allowed && query(HKEY_LOCAL_MACHINE, path)
}

impl State {
    pub(super) fn disconnect(&mut self) {
        self.desktop = None;
        self.relay = false;
        self.generation = self.generation.saturating_add(1);
    }

    pub(super) fn retire(&mut self) {
        self.disconnect();
        self.network = None;
        self.launched = false;
        broker::reset_deliveries();
    }

    pub(super) fn owns_worker(&mut self, caller: &Caller) -> bool {
        self.enabled()
            && caller.session == 0
            && self
                .network
                .as_mut()
                .is_some_and(|child| caller.same_worker(&child.owner) && child.live())
    }

    pub(super) fn target(&mut self) -> u32 {
        let enabled = self.enabled();
        if self.parking || !self.standby.accepting(enabled) {
            return 0;
        }
        self.network
            .as_mut()
            .filter(|worker| worker.starting.is_none())
            .and_then(|worker| worker.live().then_some(worker.owner.pid))
            .unwrap_or(0)
    }

    fn select_session(&mut self, session: Option<u32>) {
        if self.session != session {
            self.disconnect();
            self.session = session;
            self.launched = false;
            self.direct = None;
        }
    }

    pub(super) fn observe(&mut self, sid: &str) {
        self.select_session(broker::registered_console(sid));
        if self.desktop.as_ref().is_some_and(|d| !alive(&d.owner)) {
            self.disconnect();
        }
        if self.direct.as_ref().is_some_and(|d| !alive(d)) {
            self.direct = None;
        }
    }

    pub(super) fn status(&mut self, caller: &Caller, args: &Value) -> Value {
        let current = self.enabled()
            && self.session == Some(caller.session)
            && self.desktop.as_ref().is_some_and(|d| {
                d.owner == *caller
                    && args["pipe"] == d.transport["name"]
                    && self
                        .network
                        .as_mut()
                        .is_some_and(|w| d.transport["networkProcessId"] == w.owner.pid && w.live())
            });
        json!({"current":current,"relayConnected":current && self.relay})
    }

    pub(super) fn release(&mut self, caller: &Caller, end: bool) -> io::Result<Value> {
        if let Some(desktop) = &self.desktop {
            if desktop.owner != *caller {
                return Err(DENIED.into());
            }
            if end {
                self.retire();
            } else {
                self.disconnect();
            }
        }
        Ok(json!({"released":true}))
    }
}

impl Platform {
    pub(super) fn ensure_network(&self, state: &mut State) -> io::Result<()> {
        if !state.enabled() || state.parking || self.pending()? || !service::standby(&self.paths)? {
            return Err(DENIED.into());
        }
        if state.network.as_mut().is_some_and(Network::live) {
            return Ok(());
        }
        state.retire();
        let _image = self.installed_images()?;
        if self.pending()? || !state.enabled() {
            return Err(DENIED.into());
        }
        let mut process = Command::new(self.paths.app())
            .args(["--unattended-agent", "--console-presence"])
            .current_dir(&self.paths.product)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let pid = process.id();
        let Some(ticks) = legacy::process_start(pid).ok().flatten() else {
            stop_child(&mut process);
            return Err(DENIED.into());
        };
        state.network = Some(Network {
            owner: Caller {
                pid,
                ticks,
                session: 0,
                sid: "S-1-5-18".into(),
                image: self.paths.app().into(),
            },
            process,
            starting: Some(Instant::now() + Duration::from_secs(45)),
        });
        Ok(())
    }

    pub(super) fn claim(&self, state: &mut State, caller: &Caller) -> io::Result<Value> {
        if self.pending()? || state.session != Some(caller.session) || caller.sid != self.user.sid {
            return Err(DENIED.into());
        }
        if !state.enabled() {
            return Ok(json!({"released":true}));
        }
        state.direct = None;
        self.ensure_network(state)?;
        if let Some(desktop) = &state.desktop {
            if desktop.owner != *caller {
                return Err(DENIED.into());
            }
        } else {
            let name = format!("RemoteDebugger.Desktop.{}", rd_local_api::identifier()?);
            let mut secret = [0; 32];
            rand_core::RngCore::try_fill_bytes(&mut rand_core::OsRng, &mut secret)
                .map_err(|_| io::ErrorKind::Other)?;
            let proof: String = secret.iter().map(|b| format!("{b:02X}")).collect();
            let transport = json!({
                "name":name, "proof":proof, "serviceOwned":true, "userTools":false,
                "networkProcessId":state.network.as_ref().ok_or(DENIED)?.owner.pid,
                "desktopProcess":{"processId":caller.pid, "startTicks":caller.ticks, "sessionId":caller.session,
                    "userSid":caller.sid, "executablePath":caller.image}
            });
            state.desktop = Some(Desktop {
                owner: caller.clone(),
                transport,
            });
        }
        if state.session != broker::registered_console(&self.user.sid) || !broker::request_active()
        {
            state.disconnect();
            return Err(DENIED.into());
        }
        state.launched = true;
        self.changed.notify_all();
        Ok(
            json!({"released":false,"desktopTransport":state.desktop.as_ref().ok_or(INVALID)?.transport}),
        )
    }

    pub(super) fn prepare_desktop(&self, state: &mut State, expected: u64) -> io::Result<bool> {
        let generation = broker::generation();
        let Some(session) = state.session else {
            return Ok(false);
        };
        if state.generation != expected
            || !state.enabled()
            || self.pending()?
            || state.session != broker::registered_console(&self.user.sid)
            || !broker::request_active()
        {
            return Ok(false);
        }
        if state.desktop.is_some() {
            return Ok(true);
        }
        if state.launched || !startup_allowed(&self.user.sid) {
            return Ok(false);
        }
        broker::start_registered_receiver(session, generation)?;
        state.launched = true;
        Ok(true)
    }

    pub(super) fn attach(&self, caller: &Caller, args: &Value) -> io::Result<Value> {
        let mut state = self.lock()?;
        if !state.owns_worker(caller) {
            return Err(DENIED.into());
        }
        if let Some(ms @ (25 | 150 | 1000)) = args["watchMs"].as_u64()
            && broker::pending_deliveries() <= 0
        {
            state = self
                .changed
                .wait_timeout(state, Duration::from_millis(ms))
                .map_err(|_| io::ErrorKind::Other)?
                .0;
        }
        if state.stopping || state.shutdown {
            return Ok(json!({"active":false,"shuttingDown":true}));
        }
        if !state.owns_worker(caller) || self.pending()? || !broker::request_active() {
            return Ok(json!({"active":false}));
        }
        state.observe(&self.user.sid);
        if let Some(expected) = args.get("prepareRegistered") {
            let preparing = self.prepare_desktop(&mut state, expected.as_u64().ok_or(INVALID)?)?;
            return Ok(json!({"preparing":preparing}));
        }
        let standby = if let Some(ready) = args.get("ready") {
            let _ = ready.as_bool().ok_or(INVALID)?;
            state.network.as_mut().ok_or(DENIED)?.starting = None;
            broker::drain_deliveries()?
        } else {
            None
        };
        state.relay = args["relayConnected"] == true;
        let session = state.session.unwrap_or(0);
        let mode = i32::from(session != 0);
        Ok(json!({"active":true,"shuttingDown":false,"standby":standby,
            "serviceConsole":{"generation":state.generation,"mode":mode,"sessionId":session,
                "transport":state.desktop.as_ref().map(|d| &d.transport)}}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_owning_desktop_can_release_and_session_changes_revoke_it() {
        let owner = Caller {
            pid: 8,
            ticks: 123,
            session: 1,
            sid: "S-1-5-21-1".into(),
            image: "app.exe".into(),
        };
        let mut state = State {
            desktop: Some(Desktop {
                owner: owner.clone(),
                transport: json!({"name":"old"}),
            }),
            session: Some(1),
            relay: true,
            launched: true,
            direct: Some(owner.clone()),
            ..State::default()
        };
        let stale = Caller {
            ticks: 124,
            ..owner.clone()
        };
        assert!(state.release(&stale, true).is_err());
        state.select_session(Some(1));
        assert!(state.desktop.is_some());
        state.select_session(None);
        assert!(
            state.desktop.is_none() && state.direct.is_none() && !state.relay && !state.launched
        );
        assert_eq!(state.generation, 1);
        state.select_session(Some(2));
        assert_eq!(state.generation, 2);
    }
    #[test]
    fn disabled_or_malformed_startup_approval_denies_launch() {
        for value in [2, 6] {
            assert!(approved(&[value, 0, 0, 0, 1]));
        }
        for value in [vec![], vec![3, 0, 0, 0], vec![2, 0, 1, 0]] {
            assert!(!approved(&value));
        }
    }
}
