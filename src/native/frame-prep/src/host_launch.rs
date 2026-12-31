//! Windows application lifetime. Only the signed container has access to its
//! embedded resource digests and deployment journal. Neither can supply a path.
use crate::{cli, host_instance};
use rd_local_api::{Claim, trial};
use rd_update_job::{digest, durable, pin_file, verify_pinned};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Bindings<'a> = dyn Fn(&Value) -> io::Result<Value> + 'a;

pub(super) struct Host {
    installed: bool,
    registered: bool,
    root: PathBuf,
    profile: RefCell<Option<PathBuf>>,
    scope: RefCell<Option<PathBuf>>,
    claim: RefCell<Option<Claim>>,
}

pub(crate) fn application_path(product: &Path) -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        exe.as_os_str()
            .eq_ignore_ascii_case(product.join("RemoteDebugger.exe").as_os_str())
    })
}

impl Host {
    pub(super) fn new(request: &cli::Request) -> Self {
        Self {
            installed: request.installed,
            registered: crate::receiver::host::candidate(&request.args, &request.root),
            root: request.root.clone(),
            profile: RefCell::default(),
            scope: RefCell::default(),
            claim: RefCell::default(),
        }
    }

    fn launch(&self, request: &Value, invoke: &Bindings<'_>) -> io::Result<bool> {
        if !self.installed {
            return Ok(false);
        }
        let product = rd_local_api::product()?;
        let tray = request["action"] == "Tray";
        let controller = request["controllerOnly"] == true;
        if tray {
            if rd_local_api::tray_event().is_ok() {
                return Ok(true);
            }
        } else {
            // Setup, service repair and supervised receiver launches retain
            // their own transaction and desktop-claim protocols.
            if !application_path(&product)
                || trial::setup_pending(&self.root, &product)
                || !trial::ready_for_trial()
            {
                return Ok(false);
            }
            if controller && !rd_controller::Controller::trial_profile(&self.root) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let (image, action) = if tray {
            ("RemoteDebugger.Tray.exe", "TrayBinding")
        } else {
            ("RemoteDebugger.Desktop.exe", "DesktopBinding")
        };
        let binding = invoke(&json!({"action":action}))?;
        let (Some(expected), Some(publisher)) =
            (binding["image"].as_str(), binding["publisher"].as_str())
        else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        let path = product.join(image);
        let spawn = || -> io::Result<()> {
            durable::safe(&path)?;
            let locked = pin_file(&path)?;
            if digest(&locked)? != expected {
                return Err(io::ErrorKind::InvalidData.into());
            }
            verify_pinned(&path, publisher)?;
            let mut command = Command::new(&path);
            if tray {
                command.arg("--startup");
            } else if invoke(&json!({"action":"TrialReady"}))? != true || !trial::ready_for_trial()
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            // Keep the verified image pinned through process creation.
            command
                .current_dir(product)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(())
        };
        if tray {
            return spawn().map(|()| true);
        }
        // Local requests must share the exact executable identity of the
        // host's pipe. Never retry a successfully started child.
        open_workspace(request["action"] == "LocalWorkspace", spawn, || {
            if invoke(&json!({"action":"Recovery"}))? != true {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            rd_desktop::run_recovery(&self.root, controller, request["silent"] == true)
        })?;
        Ok(true)
    }

    pub(super) fn operation(&self, request: &Value, invoke: &Bindings<'_>) -> io::Result<Value> {
        match request["action"].as_str().unwrap_or_default() {
            "Cli" => {
                rd_desktop_cli::console::attach();
                // The managed transport uses its cancellation token while a
                // synchronous call is blocked. Register after console attach.
                invoke(request)
            }
            "Workspace" | "LocalWorkspace" => self.launch(request, invoke).map(Value::Bool),
            "Tray" => Ok(Value::Bool(self.launch(request, invoke).unwrap_or(false))),
            "Initialize" => {
                let plan = &request["plan"];
                let root = plan["dataRoot"]
                    .as_str()
                    .filter(|r| !r.trim().is_empty())
                    .map(std::path::absolute)
                    .transpose()?;
                if plan["loopbackOnly"] == true {
                    self.scope.replace(root.clone());
                }
                self.profile.replace(root);
                invoke(request)
            }
            "PendingAdmin" | "IsAdmin" => {
                let profile = self.profile.borrow();
                let root = profile.as_ref().unwrap_or(&self.root);
                Ok(Value::Bool(if request["action"] == "PendingAdmin" {
                    root.join("admin.pending.rdadmin").is_file()
                } else {
                    rd_controller::is_admin(root)
                }))
            }
            "Registered" => Ok(Value::Bool(self.registered)),
            "Receiver" if self.registered => {
                Ok(crate::receiver::host::registered(self.installed, invoke)
                    .unwrap_or(3)
                    .into())
            }
            "Receiver" => Err(io::ErrorKind::PermissionDenied.into()),
            "ApplicationPath" => Ok(Value::Bool(application_path(&rd_local_api::product()?))),
            "Acquire" => {
                let mut slot = self.claim.borrow_mut();
                let claim = match slot.as_mut() {
                    Some(claim) => claim,
                    None => slot.insert(Claim::open(self.scope.borrow().as_deref())?),
                };
                claim.acquire().map(Value::Bool)
            }
            "Activate" => Ok(Value::Bool(
                self.claim
                    .borrow()
                    .as_ref()
                    .is_some_and(|c| c.activate(true).is_ok()),
            )),
            "ShowWindow" => {
                let claim = self.claim.take().ok_or(io::ErrorKind::PermissionDenied)?;
                host_instance::show_primary(claim, || invoke(request))
            }
            _ => invoke(request),
        }
    }
}

fn open_workspace(
    local: bool,
    launch: impl FnOnce() -> io::Result<()>,
    recovery: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if local || launch().is_err() {
        return recovery();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_failed_launch_or_local_request_uses_the_embedded_workspace() {
        open_workspace(false, || Ok(()), || unreachable!()).unwrap();
        open_workspace(true, || unreachable!(), || Ok(())).unwrap();
        open_workspace(false, || Err(io::ErrorKind::NotFound.into()), || Ok(())).unwrap();
        assert_eq!(
            open_workspace(
                false,
                || Err(io::ErrorKind::InvalidData.into()),
                || Err(io::ErrorKind::PermissionDenied.into())
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    #[test]
    fn staged_host_never_launches_an_installed_image_or_claims_a_grant() {
        let host = Host::new(&cli::Request {
            args: vec![],
            root: std::env::temp_dir(),
            installed: false,
        });
        for action in ["Workspace", "Tray", "Activate"] {
            assert_eq!(
                host.operation(&json!({"action":action}), &|_| unreachable!())
                    .unwrap(),
                false
            );
        }
        assert!(
            host.operation(&json!({"action":"ShowWindow"}), &|_| unreachable!())
                .is_err()
        );
    }
}
