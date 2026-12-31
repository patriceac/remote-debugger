//! Windows process entry. Resource bytes belong to the executable and stay
//! pinned while a launch, installation or recovery operation is in progress.
mod installation;
mod receiver;
mod service;
use crate::{cli, deployment, host_launch, startup};
pub(crate) use installation::{provision, refresh};
use rd_update_job::{Product, durable, legacy, pin_file, security::Registration, storage::Paths};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    io,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{
    System::{Console::*, StationsAndDesktops::*},
    UI::WindowsAndMessaging::WSF_VISIBLE,
};

pub(crate) type Assets = dyn Fn(&str) -> io::Result<&'static [u8]>;
pub(crate) use rd_update_job::DEBUGGER_PUBLISHER as PUBLISHER;

static CANCELLED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn interrupt(event: u32) -> i32 {
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        CANCELLED.store(true, Ordering::Release);
        1
    } else {
        0
    }
}

pub(crate) fn interactive() -> bool {
    let mut flags = USEROBJECTFLAGS::default();
    let mut size = 0;
    // The station is borrowed from the process. A service station is not an
    // interactive desktop even when its user profile has a UI language.
    unsafe {
        GetUserObjectInformationW(
            GetProcessWindowStation(),
            UOI_FLAGS,
            (&raw mut flags).cast(),
            size_of_val(&flags) as u32,
            &mut size,
        ) != 0
            && flags.dwFlags & WSF_VISIBLE as u32 != 0
    }
}

struct Application<'a> {
    args: &'a [String],
    root: PathBuf,
    assets: &'a Assets,
    paths: Paths,
    plan: RefCell<Value>,
    console: Cell<bool>,
    receiver: RefCell<receiver::Receiver>,
}

impl Drop for Application<'_> {
    fn drop(&mut self) {
        if self.console.get() {
            unsafe {
                SetConsoleCtrlHandler(Some(interrupt), 0);
            }
        }
    }
}

fn portable(args: &[String]) -> bool {
    const LOCAL: &[&str] = &[
        "--controller",
        "--security",
        "--platform-service",
        "--support-provision",
        "--elevated-job",
        "--ui-job",
        "--resume-update",
        "--update-transaction",
        "--loopback-only",
    ];
    !args.first().is_some_and(|s| s.eq_ignore_ascii_case("cli"))
        && !args
            .iter()
            .any(|arg| LOCAL.iter().any(|flag| arg.eq_ignore_ascii_case(flag)))
}

impl Application<'_> {
    fn relaunch(&self) -> io::Result<bool> {
        let paths = &self.paths;
        if !portable(self.args)
            || host_launch::application_path(&paths.product)
            || !paths.config().try_exists()?
        {
            return Ok(false);
        }
        let sid = crate::user_context::standard_sid().ok_or(io::ErrorKind::PermissionDenied)?;
        let registration = Registration::at(paths, PUBLISHER, paths.config())?;
        if !interactive() || sid != registration.sid {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut locked = Vec::new();
        for path in [paths.app(), paths.broker()] {
            durable::safe(path)?;
            locked.push(pin_file(path)?);
            Product::inspect(path, PUBLISHER)?;
        }
        let id = std::process::id();
        let ticks = legacy::process_start(id)?.ok_or(io::ErrorKind::NotFound)?;
        let mut command = Command::new(paths.app());
        let mut args = self.args.iter();
        while let Some(arg) = args.next() {
            if arg == "--wait-for-process-exit" {
                args.next();
                args.next();
            } else {
                command.arg(arg);
            }
        }
        command
            .current_dir(&paths.product)
            .arg("--wait-for-process-exit")
            .arg(id.to_string())
            .arg(ticks.to_string())
            .spawn()?;
        Ok(true)
    }

    fn call(&self, request: &Value) -> io::Result<Value> {
        let action = request["action"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidInput)?;
        match action {
            "Setup" => self.setup(&request["plan"]).map(Into::into),
            "Service" => service::run().map(Into::into),
            "NetworkWorker" => receiver::network_worker(self).map(Into::into),
            "DesktopBinding" | "TrayBinding" | "TrialReady" | "Recovery" => {
                deployment::binding(action, self.assets)
            }
            "Cli" => {
                // Register after AttachConsole, which resets the system handler list.
                if unsafe { SetConsoleCtrlHandler(Some(interrupt), 1) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                self.console.set(true);
                if let Some(code) = rd_desktop_cli::viewer::route(
                    self.args,
                    &self.root,
                    rd_desktop::check_workspace,
                    |_, owner| self.pinned_desktop(Some(owner)),
                ) {
                    return Ok(code.into());
                }
                Ok(interactive().into())
            }
            "Initialize" => {
                self.plan.replace(request["plan"].clone());
                Ok(Value::Null)
            }
            "Relaunch" => Ok(self.relaunch()?.into()),
            "FinalizeProfile" => {
                if !self
                    .paths
                    .support
                    .join("pending-update.json")
                    .try_exists()?
                    && !self.paths.install.join("applying.json").try_exists()?
                {
                    let root = self.plan.borrow()["dataRoot"]
                        .as_str()
                        .map(std::path::absolute)
                        .transpose()?
                        .unwrap_or_else(|| self.root.clone());
                    // A locked profile is retried at the next launch. Authorization
                    // still validates the profile independently on every use.
                    let _ = rd_controller::Controller::finalize_profile(&root);
                }
                Ok(Value::Null)
            }
            "MachineReceiver" => Ok(self.machine_receiver()?.into()),
            "Restart" => {
                let plan = self.plan.borrow();
                let target = plan["restartTarget"]
                    .as_str()
                    .ok_or(io::ErrorKind::InvalidInput)?;
                let root = self.profile()?;
                rd_desktop::restart_connected(&root, target).map(Into::into)
            }
            "SyncPreference" => self.sync_preference().map(Into::into),
            "Claim" | "WindowStart" | "WindowTick" | "WindowStop" | "ReceiverParent"
            | "ReceiverAccess" | "ReceiverClaim" | "ReceiverNotice" => {
                self.receiver.borrow_mut().operation(self, action, request)
            }
            "ReplacementPending" => crate::cli_platform::replacement_pending().map(Into::into),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unknown Windows operation.",
            )),
        }
    }

    fn machine_receiver(&self) -> io::Result<bool> {
        Ok(host_launch::application_path(&self.paths.product)
            && !self.root.join("internet.dpapi").try_exists()?
            && rd_update_job::service::trial::registered_updater(&self.paths)?)
    }

    fn profile(&self) -> io::Result<PathBuf> {
        Ok(self.plan.borrow()["dataRoot"]
            .as_str()
            .map(std::path::absolute)
            .transpose()?
            .unwrap_or_else(|| self.root.clone()))
    }

    fn pinned_desktop(&self, owner: Option<&str>) -> io::Result<(PathBuf, std::fs::File)> {
        let image = self.paths.product.join("RemoteDebugger.Desktop.exe");
        durable::safe(&image)?;
        let held = pin_file(&image)?;
        let binding = deployment::binding("DesktopBinding", self.assets)?;
        let hash = rd_update_job::digest(&held)?;
        if binding["image"] != hash
            || binding["publisher"] != PUBLISHER
            || owner.is_some_and(|owner| owner != hash)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        rd_update_job::verify_pinned(&image, PUBLISHER)?;
        Ok((image, held))
    }

    fn sync_preference(&self) -> io::Result<i32> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::WAIT_TIMEOUT, System::Threading::WaitForSingleObject,
        };
        if !interactive()
            || !host_launch::application_path(&self.paths.product)
            || !rd_local_api::trial::active_user()
        {
            return Ok(2);
        }
        let parent = rd_local_api::desktop_parent(crate::receiver::host::parent()? as u32)?;
        // Keep the installed workspace pair and build metadata stable until
        // the broker has acknowledged the calling user's saved choice.
        let _metadata = pin_file(&self.paths.product.join("build-info.json"))?;
        let _host = rd_desktop::check_workspace(&self.root)?;
        let _desktop = self.pinned_desktop(None)?;
        if rd_desktop::support_active()
            || deployment::binding("TrialReady", self.assets)? != true
            || !rd_local_api::trial::active_user()
            || unsafe { WaitForSingleObject(parent.as_raw_handle(), 0) } != WAIT_TIMEOUT
        {
            return Ok(3);
        }
        receiver::synchronize(self)?;
        Ok(0)
    }
}

fn execute(args: &[String], assets: &Assets) -> io::Result<i32> {
    let paths = Paths::system()?;
    let image = std::env::current_exe()?;
    let installed = [paths.app(), paths.broker()]
        .iter()
        .any(|p| p.as_os_str().eq_ignore_ascii_case(image.as_os_str()));
    let root = rd_local_api::user_root()?;
    let request = cli::Request {
        args: args.to_vec(),
        root: root.clone(),
        installed,
    };
    let application = Application {
        args,
        root,
        assets,
        paths,
        plan: RefCell::new(Value::Null),
        console: Cell::new(false),
        receiver: RefCell::default(),
    };
    let host = host_launch::Host::new(&request);
    startup::run(
        request,
        &|message| host.operation(message, &|binding| application.call(binding)),
        &|| CANCELLED.load(Ordering::Acquire),
        &rd_desktop_cli::console::write,
    )
}

pub fn windows_main(args: Vec<String>, assets: &Assets) -> i32 {
    use windows_sys::Win32::{System::Com::*, UI::HiDpi::*};
    // The host creates the first UI window only after entering the same
    // per-monitor-aware, single-threaded apartment as the standalone desktop.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) } < 0 {
        return 2;
    }
    let result = execute(&args, assets);
    unsafe { CoUninitialize() };
    match result {
        Ok(code) => code,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => 3,
        Err(_) => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controller_and_update_modes_never_relaunch_as_the_registered_agent() {
        for flag in [
            "--controller",
            "--SECURITY",
            "--resume-update",
            "--loopback-only",
            "cli",
        ] {
            assert!(!portable(&[flag.into()]));
        }
        assert!(portable(&["--startup".into()]));
    }
    #[test]
    fn unsupported_installer_invocation_fails_before_opening_resources() {
        let never = |_: &str| -> io::Result<&'static [u8]> { panic!("unexpected resource access") };
        assert_eq!(
            windows_main(
                vec!["--installer-begin-upgrade".into(), "bad".into()],
                &never
            ),
            2
        );
    }
}
