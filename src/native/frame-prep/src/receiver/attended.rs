//! Interactive receiver UI. A launch switch never authorizes sharing. The
//! registered broker, the live console, the actual user process and current
//! consent must all agree before a visible notice can release the sender.
use super::{active::Desktop, host};
use crate::{application, deployment, host_launch, service_control, sharing, wts};
use rd_controller::wire;
use rd_desktop::{
    ActiveTray, Activity, TrayAction,
    preferences::{Language, Preferences},
};
use rd_notice::{Mode, Notice, Status, Style};
use rd_update_job::{digest_id, legacy::process_start, security::current_user};
use serde::Deserialize;
use serde_json::Value;
use std::{
    io,
    os::windows::io::AsRawHandle,
    path::Path,
    ptr::null_mut,
    time::{Duration, Instant},
};
use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
    time::{sleep, timeout},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::{
        Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe},
        RemoteDesktop::ProcessIdToSessionId,
    },
};
use zeroize::Zeroize;

const BOOTSTRAP: &str = "RemoteDebugger.ConsoleShare.";
const CONTROL: &str = "RemoteDebugger.Desktop.";
const LIMIT: Duration = Duration::from_secs(22);

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn valid_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn console() -> io::Result<i32> {
    let mut session = 0;
    if !application::interactive()
        || deployment::elevated()?
        || unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0
        || session == 0
        || session != wts::rd_console_active()
    {
        return Err(denied());
    }
    i32::try_from(session).map_err(|_| denied())
}

async fn connect(name: &str) -> io::Result<NamedPipeClient> {
    let path = format!(r"\\.\pipe\{name}");
    loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&path)
        {
            Ok(pipe) => {
                let mut pid = 0;
                if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0
                    || pid == 0
                {
                    return Err(denied());
                }
                // Verify this exact bootstrap endpoint, not a second connection
                // to the normal service pipe, before accepting any payload.
                service_control::inspect(false, pid)?;
                return Ok(pipe);
            }
            Err(e)
                if matches!(
                    e.raw_os_error().map(|n| n as u32),
                    Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
                ) =>
            {
                sleep(Duration::from_millis(25)).await
            }
            Err(e) => return Err(e),
        }
    }
}

fn live(pipe: &NamedPipeClient) -> bool {
    let mut available = 0;
    unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        ) != 0
            && available == 0
    }
}

struct Grant(Value);
impl Drop for Grant {
    fn drop(&mut self) {
        if let Some(Value::String(proof)) =
            self.0.get_mut("transport").and_then(|t| t.get_mut("proof"))
        {
            proof.zeroize();
        }
    }
}

struct Access<'a> {
    mode: i32,
    scope: Option<&'a str>,
    session: i32,
}

impl Access<'_> {
    fn state(&self, established: bool) -> i32 {
        let unlocked = wts::rd_console_active() == self.session as u32
            && wts::rd_console_locked(self.session) == 0;
        let normal = unlocked && sharing::local();
        let approved = self.scope.is_none_or(sharing::scope_enabled);
        host::attended_state(
            u32::from(unlocked)
                | (u32::from(normal) << 1)
                | (u32::from(approved) << 2)
                | (u32::from(established) << 3),
        )
    }
}

impl Grant {
    fn access(&self, session: i32) -> io::Result<Access<'_>> {
        let transport = &self.0["transport"];
        let process = &transport["desktopProcess"];
        let machine = match &self.0["machineScope"] {
            Value::Null => None,
            Value::String(scope) if digest_id(scope) => Some(scope.as_str()),
            _ => return Err(denied()),
        };
        let approved = self.0["alreadyApproved"].as_bool().ok_or_else(denied)?;
        let pid = std::process::id();
        let user = current_user()?;
        let path = std::env::current_exe()?;
        let started = process_start(pid)?.ok_or_else(denied)?;
        if !valid_transport(transport, machine.is_some())
            || process["sessionId"] != session
            || process["processId"] != pid
            || process["startTicks"] != started
            || !process["executablePath"].as_str().is_some_and(|s| {
                path.as_os_str()
                    .eq_ignore_ascii_case(std::ffi::OsStr::new(s))
            })
        {
            return Err(denied());
        }
        let facts = u32::from(process["userSid"] == user)
            | (u32::from(user != "S-1-5-18") << 1)
            | (u32::from(machine.is_some()) << 2)
            | (u32::from(machine.is_some_and(sharing::scope_enabled)) << 3)
            | (u32::from(approved) << 4);
        let mode = host::attended_request(session, session, pid as i32, facts);
        if mode == 0 {
            return Err(denied());
        }
        Ok(Access {
            mode,
            scope: machine,
            session,
        })
    }
}

fn valid_transport(transport: &Value, machine: bool) -> bool {
    transport["name"]
        .as_str()
        .is_some_and(|s| valid_name(s, CONTROL))
        && transport["networkProcessId"]
            .as_i64()
            .is_some_and(|p| p > 0 && p <= i32::MAX as i64 && p != i64::from(std::process::id()))
        && transport["proof"].as_str().is_some_and(digest_id)
        && matches!(
            transport.get("serviceOwned"),
            None | Some(Value::Bool(false))
        )
        && transport["bootId"].is_null()
        && transport["pendingRestartBinding"].is_null()
        && match transport.get("userTools") {
            None | Some(Value::Bool(false)) => true,
            Some(Value::Bool(true)) => machine,
            _ => false,
        }
}

fn display(root: &Path) -> (Language, Style) {
    let prefs = Preferences::load(root);
    let lang = prefs.language.resolved();
    let language = match lang {
        Language::French => rd_notice::Language::French,
        Language::Spanish => rd_notice::Language::Spanish,
        _ => rd_notice::Language::English,
    };
    (
        lang,
        Style {
            language,
            dark: prefs.theme.dark(),
            mode: Mode::Connected,
        },
    )
}

struct Announced {
    style: Style,
    notice: Option<Notice>,
    tray: ActiveTray,
}
impl Announced {
    fn show(root: &Path, installed_session: bool) -> io::Result<Self> {
        let (lang, style) = display(root);
        let notice = Notice::show(style)?;
        if notice.poll() != Status::Visible {
            return Err(denied());
        }
        Ok(Self {
            style,
            notice: Some(notice),
            tray: ActiveTray::show(lang, installed_session)?,
        })
    }
    fn poll(&mut self) -> TrayAction {
        let action = self.tray.poll();
        if matches!(action, TrayAction::End | TrayAction::Closed) {
            return action;
        }
        let status = self.notice.as_ref().map(Notice::poll);
        match status {
            Some(Status::EndSupport) => return TrayAction::End,
            Some(Status::Failed) => return TrayAction::Closed,
            Some(Status::Dismissed | Status::Expired) => self.notice = None,
            _ => (),
        }
        if action == TrayAction::View || status == Some(Status::ViewSession) {
            if self.style.mode == Mode::Details
                && let Some(details) = self.notice.as_ref()
            {
                details.activate();
            } else {
                self.notice = None;
                self.style.mode = Mode::Details;
                let Ok(details) = Notice::show(self.style) else {
                    return TrayAction::Closed;
                };
                details.activate();
                self.notice = Some(details);
            }
        }
        TrayAction::None
    }
}

pub(crate) fn run(root: &Path, name: &str, presence: bool) -> io::Result<i32> {
    if !valid_name(name, BOOTSTRAP) || !host_launch::application_path(&rd_local_api::product()?) {
        return Ok(3);
    }
    let session = console()?;
    let image = std::env::current_exe()?;
    let _image = rd_update_job::pin_file(&image)?;
    rd_update_job::Product::inspect(&image, application::PUBLISHER)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut pipe = rt.block_on(async {
        timeout(LIMIT, connect(name))
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
    })?;
    if presence {
        let reply = rt.block_on(async {
            timeout(LIMIT, wire::read(&mut pipe))
                .await
                .map_err(|_| io::ErrorKind::TimedOut)?
        })?;
        let scope = reply
            .as_str()
            .filter(|s| s.is_empty() || digest_id(s))
            .ok_or_else(denied)?;
        return rd_desktop::run_presence(root, scope, || {
            (wts::rd_console_active() == session as u32 && live(&pipe))
                .then(|| sharing::scope_enabled(scope))
        });
    }
    // A verified, idle broker may keep the pre-launched process waiting.
    // No tray, sender, user permissions or data channel exists at this point.
    let grant=Grant(rt.block_on(async {
        tokio::select! {
            result=wire::read(&mut pipe)=>result,
            _=async {while wts::rd_console_active()==session as u32{sleep(Duration::from_millis(250)).await;}}=>Err(denied())
        }
    })?);
    let deadline = Instant::now() + LIMIT;
    let access = grant.access(session)?;
    host::attended_wait(access.mode == 3, || {
        if wts::rd_console_active() != session as u32 || !live(&pipe) {
            -1
        } else {
            i32::from(sharing::local())
        }
    });
    let allowed = || Instant::now() < deadline && live(&pipe) && access.state(false) == 3;
    if !allowed() {
        return Ok(3);
    }
    if access.mode == 1 && !rd_notice::invite(display(root).1, allowed) {
        return Ok(0);
    }
    if !allowed() {
        return Ok(3);
    }
    let mut visible = Announced::show(root, true)?;
    if !allowed() {
        return Ok(3);
    }
    let desktop = Desktop::start(root, &grant.0["transport"])?;
    if !allowed() || visible.poll() != TrayAction::None {
        return Ok(3);
    }
    rt.block_on(async {
        timeout(
            deadline.saturating_duration_since(Instant::now()),
            wire::send(&mut pipe, &true),
        )
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    })?;
    drop(pipe);
    let _hold = Activity::hold();
    while desktop.current() && rd_notice::pump(33) {
        match access.state(true) {
            0 => break,
            1 => {
                desktop.end();
                break;
            }
            _ => (),
        }
        match visible.poll() {
            TrayAction::End => {
                desktop.end();
                break;
            }
            TrayAction::Closed => break,
            _ => (),
        }
    }
    Ok(0)
}

#[derive(Deserialize)]
struct Report {
    current: bool,
    paired: bool,
    busy: bool,
    connected: bool,
    ready: bool,
    updating: bool,
    started: i64,
}

impl Report {
    fn flags(&self) -> u32 {
        u32::from(self.current)
            | (u32::from(self.paired) << 1)
            | (u32::from(self.busy) << 2)
            | (u32::from(self.connected) << 4)
            | (u32::from(self.ready) << 5)
            | (u32::from(self.updating) << 6)
    }
}

/// Registered receivers exit after a short idle period. The workspace keeps
/// listening, but uses the same notice, activity lease and per-session stop.
#[derive(Default)]
pub(crate) struct SessionNotice {
    state: host::Notice,
    clock: Option<Instant>,
    hold: Option<Activity>,
    visible: Option<(i64, Announced)>,
}

impl SessionNotice {
    fn update(
        &mut self,
        root: &Path,
        report: &Report,
        quit_when_idle: bool,
        installed: bool,
    ) -> io::Result<bool> {
        let clock = self.clock.get_or_insert_with(Instant::now);
        let actions = host::receiver_notice(
            &mut self.state,
            clock.elapsed().as_millis() as i64 + 1,
            report.started,
            report.flags(),
            quit_when_idle,
        );
        if actions & host::QUIT != 0 {
            *self = Self::default();
            return Ok(false);
        }
        // The paired lease survives a transient disconnect until the grant
        // expires, so Windows cannot sleep or replace the app mid-reconnect.
        if installed && report.paired {
            self.hold.get_or_insert_with(Activity::hold);
        } else {
            self.hold.take();
        }
        if actions & host::CLEAR != 0 {
            self.visible = None;
        }
        if actions & host::SHOW != 0 {
            self.visible = Some((report.started, Announced::show(root, installed)?));
        }
        Ok(true)
    }

    fn poll(&mut self) -> io::Result<Option<i64>> {
        if let Some((id, notice)) = self.visible.as_mut() {
            match notice.poll() {
                TrayAction::End => return Ok(Some(*id)),
                TrayAction::Closed => return Err(denied()),
                _ => (),
            }
        }
        Ok(None)
    }

    pub(crate) fn window(
        &mut self,
        root: &Path,
        status: &Value,
        installed: bool,
    ) -> io::Result<Option<i64>> {
        self.update(root, &Report::deserialize(status)?, false, installed)?;
        self.poll()
    }
}

pub(crate) fn registered(
    root: &Path,
    mut poll: impl FnMut() -> io::Result<Value>,
    mut stop: impl FnMut(i64) -> io::Result<()>,
) -> io::Result<bool> {
    let session = console()?;
    let mut next = Instant::now();
    let mut notice = SessionNotice::default();
    while wts::rd_console_active() == session as u32 && rd_notice::pump(33) {
        let now = Instant::now();
        if now >= next {
            next = now + Duration::from_millis(200);
            if !notice.update(root, &serde_json::from_value(poll()?)?, true, true)? {
                break;
            }
        }
        if let Some(id) = notice.poll()? {
            // A queued click cannot stop a later support session.
            let current: Report = serde_json::from_value(poll()?)?;
            if current.current && current.paired && current.started == id {
                stop(id)?;
                break;
            }
            notice.visible = None;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn idle_workspace_keeps_listening_and_announces_once_per_connected_grant() {
        let mut state = host::Notice::default();
        let mut report: Report = serde_json::from_value(json!({
            "current":true,"paired":false,"busy":false,"connected":false,
            "ready":true,"updating":false,"started":0
        }))
        .unwrap();
        let mut step = |time, report: &Report| {
            host::receiver_notice(&mut state, time, report.started, report.flags(), false)
        };
        assert_eq!(step(1, &report) & host::QUIT, 0);
        assert_eq!(step(15_000, &report) & host::QUIT, 0);
        report.paired = true;
        report.started = 4;
        assert_eq!(step(16_000, &report) & host::SHOW, 0);
        report.connected = true;
        assert_ne!(step(17_000, &report) & host::SHOW, 0);
        assert_eq!(step(18_000, &report) & host::SHOW, 0);
        report.started = 7;
        assert_ne!(step(19_000, &report) & host::SHOW, 0);
        report.paired = false;
        assert_ne!(step(20_000, &report) & host::CLEAR, 0);
        report.current = false;
        assert_ne!(step(21_000, &report) & host::QUIT, 0);
    }

    #[test]
    fn bootstrap_cannot_select_another_endpoint_or_elevate_a_share() {
        let id = "A".repeat(32);
        assert!(valid_name(&format!("{BOOTSTRAP}{id}"), BOOTSTRAP));
        assert!(!valid_name(&format!("{BOOTSTRAP}{id}/other"), BOOTSTRAP));
        let mut transport =
            json!({"name":format!("{CONTROL}{id}"),"proof":"B".repeat(64),"networkProcessId":42});
        assert!(valid_transport(&transport, false));
        transport["userTools"] = true.into();
        assert!(!valid_transport(&transport, false));
        assert!(valid_transport(&transport, true));
        transport["serviceOwned"] = true.into();
        assert!(!valid_transport(&transport, true));
        transport["serviceOwned"] = false.into();
        transport["bootId"] = "stale".into();
        assert!(!valid_transport(&transport, true));
    }
}
