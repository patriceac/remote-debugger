//! Same-user desktop activation and bounded MCP command transport. The GUI
//! thread owns the workspace mutex. Named-pipe I/O runs on a separate thread.
mod cli;
pub mod desktop_state;
mod identity;
pub mod incoming;
mod protocol;
pub mod trial;

pub use cli::{
    local_request, run_connected, run_connected_with_fallback, worker_local_read, workspace_scope,
};
pub use identity::{
    desktop_mutex, desktop_parent, machine_name, product, support_paths, tray_event, user_root,
    wake_self,
};
pub use protocol::{Command, controller_id, device_id, failure, identifier, remote_id, uuid};

use identity::{Identity, Workspace};
use protocol::LIMIT;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer},
    runtime::{Builder, Runtime},
    sync::oneshot,
    time::{sleep, timeout},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    UI::WindowsAndMessaging::AllowSetForegroundWindow,
};

pub enum Event {
    Activate,
    Request(Request),
}

/// Validate live state, session and permissions at the point of action on the
/// GUI thread. If the caller goes away, discard the request without replaying.
pub struct Request {
    pub command: Box<Command>,
    reply: oneshot::Sender<Result<Value, (String, String)>>,
    deadline: Instant,
}

impl Request {
    pub fn cancelled(&self) -> bool {
        self.reply.is_closed() || Instant::now() >= self.deadline
    }

    pub fn ok(self, data: Value) {
        let _ = self.reply.send(Ok(data));
    }

    pub fn fail(self, code: impl Into<String>, message: impl Into<String>) {
        let _ = self.reply.send(Err((code.into(), message.into())));
    }
}

pub struct Instance {
    _workspace: Workspace,
    target: String,
    stop: Option<oneshot::Sender<()>>,
    listener: Option<JoinHandle<()>>,
}

/// A host may need the GUI lock before it creates a window or can receive
/// commands. Acquisition, transfer to the listener and release stay on its UI thread.
pub struct Claim {
    identity: Identity,
    path: String,
    workspace: Workspace,
}

fn runtime() -> io::Result<Runtime> {
    Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
}

fn pipe_path(name: &str) -> String {
    format!(r"\\.\pipe\{name}.activate")
}

/// Check which application owns the workspace before forwarding startup or
/// a CLI invocation to the pinned installed panel. No command, arguments or
/// activation are sent to the probe. Never call this to replay a request.
pub fn installed_panel_running(version: &str) -> bool {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetClassNameW, GetWindowThreadProcessId,
    };
    // Do not touch the live controller's pipe on each native CLI request.
    // The title and class are only a cheap hint. Identity comes from the OS.
    let title: Vec<u16> = format!("Remote Debugger {version}\0")
        .encode_utf16()
        .collect();
    let mut hwnd = null_mut();
    let mut class = [0u16; 256];
    loop {
        hwnd = unsafe { FindWindowExW(null_mut(), hwnd, null(), title.as_ptr()) };
        if hwnd.is_null() {
            return false;
        }
        let size = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        let name = String::from_utf16_lossy(&class[..size.max(0) as usize]);
        if name.starts_with("WindowsForms10.Window.") {
            break;
        }
        if name == "RemoteDebugger.Native.Workspace" {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            if pid != 0 && Identity::host_window(pid).unwrap_or(false) {
                break;
            }
        }
    }
    let Ok(identity) = Identity::current() else {
        return false;
    };
    let (Ok(name), Ok(rt)) = (identity.name(None), runtime()) else {
        return false;
    };
    let wait = Duration::from_secs(1);
    rt.block_on(async {
        let probe = async {
            let mut pipe = open(&pipe_path(&name), wait).await?;
            let pid = pipe.read_u32_le().await?;
            identity.panel_owner(&pipe, pid)
        };
        matches!(timeout(wait, probe).await, Ok(Ok(())))
    })
}

impl Instance {
    /// Return None when another instance already owns this workspace. The
    /// callback must queue the event without waiting for a GUI response.
    pub fn claim(
        silent: bool,
        post: impl Fn(Event) -> bool + Send + 'static,
    ) -> io::Result<Option<Self>> {
        Self::start(silent, None, false, post)
    }

    /// The installed host also serves the native recovery workspace. Allow
    /// activation across the two images, never cross-image commands.
    pub fn claim_panel(
        silent: bool,
        post: impl Fn(Event) -> bool + Send + 'static,
    ) -> io::Result<Option<Self>> {
        Self::start(silent, None, true, post)
    }

    /// Match the isolated loopback lab's separate, explicit --data-root.
    pub fn claim_loopback(
        root: &Path,
        silent: bool,
        post: impl Fn(Event) -> bool + Send + 'static,
    ) -> io::Result<Option<Self>> {
        Self::start(silent, Some(root), false, post)
    }

    fn start(
        silent: bool,
        scope: Option<&Path>,
        panel: bool,
        post: impl Fn(Event) -> bool + Send + 'static,
    ) -> io::Result<Option<Self>> {
        let mut claim = Claim::open(scope)?;
        if !claim.acquire()? {
            if silent || claim.activate(panel).is_ok() {
                return Ok(None);
            }
            if !claim.acquire()? {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Could not activate the existing Remote Debugger workspace.",
                ));
            }
        }
        let target = if panel {
            Some(format!("local-{}", identifier()?))
        } else {
            None
        };
        claim.listen(target, post).map(Some)
    }

    pub fn target_id(&self) -> &str {
        &self.target
    }
}

impl Claim {
    pub fn open(scope: Option<&Path>) -> io::Result<Self> {
        let identity = Identity::current()?;
        let name = identity.name(scope)?;
        let workspace = identity.mutex(&name)?;
        Ok(Self {
            identity,
            path: pipe_path(&name),
            workspace,
        })
    }

    pub fn acquire(&mut self) -> io::Result<bool> {
        self.workspace.acquire()
    }

    pub fn activate(&self, panel: bool) -> io::Result<()> {
        runtime()?.block_on(activate(&self.identity, &self.path, panel))
    }

    pub fn listen(
        mut self,
        panel_target: Option<String>,
        post: impl Fn(Event) -> bool + Send + 'static,
    ) -> io::Result<Instance> {
        if !self.acquire()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let Self {
            identity,
            path,
            workspace,
        } = self;
        let rt = runtime()?;
        let pipe = {
            let _context = rt.enter();
            identity.server(&path)?
        };
        let panel = panel_target.is_some();
        let target = match panel_target {
            Some(target) if protocol::local_id(&target) => target,
            Some(_) => return Err(io::ErrorKind::InvalidInput.into()),
            None => format!("local-{}", identifier()?),
        };
        let desktop = target.clone();
        let machine = machine_name()?;
        let (stop, closed) = oneshot::channel();
        let listener = thread::Builder::new()
            .name("rd-activation".into())
            .spawn(move || {
                rt.block_on(async move {
                    let serve = async {
                        let mut next = Some(pipe);
                        loop {
                            if let Some(mut pipe) = next.take()
                                && pipe.connect().await.is_ok()
                            {
                                let _ =
                                    handle(&mut pipe, &identity, &desktop, &machine, panel, &post)
                                        .await;
                            }
                            // A closing peer can briefly retain the previous pipe.
                            // Do not fall back to a second, unverified pipe instance.
                            next = identity.server(&path).ok();
                            if next.is_none() {
                                sleep(Duration::from_millis(50)).await;
                            }
                        }
                    };
                    tokio::select! { biased; _ = closed => {}, _ = serve => {} }
                });
            })?;
        Ok(Instance {
            _workspace: workspace,
            target,
            stop: Some(stop),
            listener: Some(listener),
        })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.listener.take() {
            let _ = worker.join();
        }
    }
}

async fn read_body<T: DeserializeOwned>(pipe: &mut (impl AsyncRead + Unpin)) -> io::Result<T> {
    let length = pipe.read_u32().await? as usize;
    if !(1..=LIMIT).contains(&length) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid local command length.",
        ));
    }
    let mut body = vec![0; length];
    pipe.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

async fn write_body(
    pipe: &mut (impl AsyncWrite + Unpin),
    value: &impl Serialize,
) -> io::Result<()> {
    let body = serde_json::to_vec(value)?;
    if body.len() > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Local message exceeds 4 MiB.",
        ));
    }
    pipe.write_u32(body.len() as u32).await?;
    pipe.write_all(&body).await?;
    pipe.flush().await
}

async fn handle(
    pipe: &mut NamedPipeServer,
    identity: &Identity,
    target: &str,
    machine: &str,
    panel: bool,
    post: &impl Fn(Event) -> bool,
) -> io::Result<()> {
    // The pinned desktop probes a panel's PID to choose the CLI owner. For
    // that same-user probe only, expose the PID before checking the image.
    // No action or request acknowledgement precedes peer verification.
    let mut peer = if panel {
        None
    } else {
        Some(identity.verify(pipe, None)?)
    };
    let command = timeout(Duration::from_secs(2), async {
        pipe.write_u32_le(std::process::id()).await?;
        let opcode = pipe.read_u8().await?;
        if peer.is_none() {
            peer = Some(if opcode == 1 {
                identity.panel_activation(pipe, None)?
            } else {
                identity.verify(pipe, None)?
            });
        }
        match opcode {
            1 if post(Event::Activate) => {
                pipe.write_u8(1).await?;
                Ok::<_, io::Error>(None)
            }
            2 => {
                pipe.write_u8(3).await?;
                let command: Command = read_body(pipe).await?;
                command.validate()?;
                Ok(Some(command))
            }
            _ => Err(io::ErrorKind::PermissionDenied.into()),
        }
    })
    .await??;
    let Some(command) = command else {
        return Ok(());
    };
    let budget = Duration::from_secs(command.timeout_seconds.into());
    timeout(budget, async {
        let id = command.id.clone();
        let mut reply = if command.operation != "local.status" && command.target_id != target {
            failure(&id, &command.target_id, "target_changed", "The desktop restarted. Check local_status again.")
        } else {
            let (send, receive) = oneshot::channel();
            let request = Request { command: Box::new(command), reply: send, deadline: Instant::now() + budget };
            if !post(Event::Request(request)) {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            // A client owns one command per connection. EOF or further bytes
            // cancel a pending GUI operation and release this listener.
            tokio::select! {
                biased;
                _ = pipe.read_u8() => return Ok(()),
                result = receive => match result {
                    Ok(Ok(data)) => json!({
                        "id": id, "ok": true, "targetId": target, "machine": machine,
                        "data": data, "rpcOk": true, "exitCode": null,
                        "error": null, "message": null,
                    }),
                    Ok(Err((code, message))) => failure(&id, target, &code, &message),
                    Err(_) => failure(&id, target, "local_failed", "The request was not completed."),
                }
            }
        };
        if reply["targetId"] == target {
            reply["machine"] = machine.into();
        }
        write_body(pipe, &reply).await
    }).await?
}

async fn open(path: &str, wait: Duration) -> io::Result<NamedPipeClient> {
    timeout(wait, async {
        loop {
            match ClientOptions::new()
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(path)
            {
                Err(e)
                    if matches!(
                        e.raw_os_error().map(|n| n as u32),
                        Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)
                    ) =>
                {
                    sleep(Duration::from_millis(25)).await
                }
                result => return result,
            }
        }
    })
    .await?
}

async fn activate(identity: &Identity, path: &str, panel: bool) -> io::Result<()> {
    let wait = Duration::from_secs(5);
    timeout(wait, async {
        let mut pipe = open(path, wait).await?;
        let pid = pipe.read_u32_le().await?;
        let _peer = if panel {
            identity.panel_activation(&pipe, Some(pid))?
        } else {
            identity.verify(&pipe, Some(pid))?
        };
        // SAFETY: the OS confirmed this exact desktop PID for our session.
        unsafe {
            AllowSetForegroundWindow(pid);
        }
        pipe.write_u8(1).await?;
        if pipe.read_u8().await? != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    })
    .await?
}

pub fn send(
    command: &Command,
    loopback_root: Option<&Path>,
    cancelled: impl Fn() -> bool,
    wake: impl FnOnce() -> bool,
) -> io::Result<Value> {
    command.validate()?;
    let identity = Identity::current()?;
    let path = pipe_path(&identity.name(loopback_root)?);
    let duration = Duration::from_secs(command.timeout_seconds.into());
    runtime()?.block_on(async {
        let request = async {
            let mut pipe = match open(&path, Duration::from_millis(1500)).await {
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                    if command.operation != "local.status" || loopback_root.is_some() || !wake() {
                        return Ok(failure(
                            &command.id,
                            &command.target_id,
                            "local_unavailable",
                            "Open Remote Debugger in this Windows session first.",
                        ));
                    }
                    open(&path, Duration::from_secs(10)).await?
                }
                result => result?,
            };
            let pid = pipe.read_u32_le().await?;
            let _peer = identity.verify(&pipe, Some(pid))?;
            pipe.write_u8(2).await?;
            if pipe.read_u8().await? != 3 {
                return Ok(failure(
                    &command.id,
                    &command.target_id,
                    "local_unsupported",
                    "Update the desktop client to use local controls.",
                ));
            }
            write_body(&mut pipe, command).await?;
            read_body(&mut pipe).await
        };
        let stopped = async {
            while !cancelled() {
                sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            biased;
            _ = stopped => Err(io::ErrorKind::Interrupted.into()),
            result = timeout(duration, request) => result?,
        }
    })
}
