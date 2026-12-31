//! The installed support broker has a paired signed image. Only that exact,
//! pinned product build may handle provisioning or platform-specific commands.
//! Never resolve it from PATH, the working directory, or a request parameter.
use std::{
    ffi::OsString,
    fs::File,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};
use windows_sys::Win32::{System::Com::CoTaskMemFree, UI::Shell::*};
pub struct Installed {
    pub path: PathBuf,
    _image: File,
}
pub fn product() -> io::Result<PathBuf> {
    folder(&FOLDERID_ProgramFiles)
}
pub fn user_root() -> io::Result<PathBuf> {
    folder(&FOLDERID_LocalAppData)
}
fn folder(id: &windows_sys::core::GUID) -> io::Result<PathBuf> {
    let mut raw = std::ptr::null_mut();
    unsafe {
        if SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut raw) < 0 || raw.is_null() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1
        }
        let folder = OsString::from_wide(std::slice::from_raw_parts(raw, len));
        CoTaskMemFree(raw.cast());
        Ok(PathBuf::from(folder).join("RemoteDebugger"))
    }
}
impl Installed {
    pub fn open() -> io::Result<Self> {
        let directory = product()?;
        let path = directory.join("RemoteDebugger.exe");
        let publisher = option_env!("RD_PUBLISHER_PIN").ok_or(io::ErrorKind::Unsupported)?;
        let manifest = rd_update_job::pin_file(&directory.join("build-info.json"))?;
        if manifest.metadata()?.len() > 65536 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let meta: serde_json::Value = serde_json::from_reader(manifest)?;
        let pin = meta["executableSha256"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidData)?;
        // The signed broker embeds the pinned tray, which pins this desktop.
        // Derive the paired image value from the admin-only installation, then
        // authenticate its product, role and publisher independently.
        let image = rd_update_job::pin_file(&path)?;
        if meta["localTrial"] != true
            || meta["version"] != crate::model::VERSION
            || !rd_update_job::Product::verify(&path, crate::model::VERSION, pin, publisher)?
                .standby
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The installed support build changed.",
            ));
        }
        Ok(Self {
            path,
            _image: image,
        })
    }
}

use crate::{
    App, Event,
    draw::wide,
    model::{Action, Page},
};
use std::process::Command;
use windows_sys::{
    Win32::{Foundation::*, System::Threading::*},
    core::w,
};

pub fn busy() -> bool {
    unsafe {
        let active = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, crate::activity::EVENT);
        if active.is_null() {
            return GetLastError() != ERROR_FILE_NOT_FOUND;
        }
        let result = WaitForSingleObject(active, 0) != WAIT_TIMEOUT;
        CloseHandle(active);
        result
    }
}
pub struct Maintenance {
    _image: Installed,
    modules: crate::maintenance::Modules,
    target: String,
    computer: String,
    revision: u64,
}

pub enum Transition {
    Maintenance(io::Result<Maintenance>),
    Support(io::Result<bool>),
    Sharing(io::Result<()>),
}

fn checked_install(root: &std::path::Path) -> io::Result<Installed> {
    let image = Installed::open()?;
    verify_desktop()?;
    if user_root()? != root
        || !crate::presence::ready_for_trial()
        || crate::presence::setup_pending(root, &product()?)
        || busy()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(image)
}

fn warning(owner: usize, message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        MessageBoxW(
            owner as HWND,
            wide(message).as_ptr(),
            w!("Remote Debugger"),
            MB_OK | MB_ICONWARNING,
        );
    }
}

impl App {
    fn panel_allowed(&self, page: Page) -> bool {
        !self.isolated
            && !self.view_only
            && self.view.can_control
            && !self.view.status.connecting
            && !self.view.status.connected
            && !self.view.status.ending
            && self.playback.is_none()
            && self.view.page == page
            && !self.closing
            && !self.minimized
            && !self.view.modal
            && !self.view.device_modal()
            && !self.view.phone_modal()
            && self.local.hidden_since.is_none()
            && self.local.pending_discovery.is_empty()
            && !self.local.discovering
            && !busy()
    }

    fn maintenance_peer(&self) -> Option<&crate::Peer> {
        if !self.panel_allowed(Page::Connection) {
            return None;
        }
        let peer = self.current_device()?;
        (peer.platform == "windows"
            && rd_update_job::digest_id(&peer.fingerprint)
            && self.controller.as_ref()?.may_manage(peer))
        .then_some(peer)
    }

    pub fn open_maintenance(&mut self) {
        if self.installed_busy {
            return;
        }
        let Some(peer) = self.maintenance_peer().cloned() else {
            return;
        };
        let Some(client) = self.controller.clone() else {
            return;
        };
        self.installed_busy = true;
        self.invalidate_discovery();
        let revision = self.local.selection_revision;
        let root = self.view.root.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let prepare = || {
                let image = checked_install(&root)?;
                let modules = crate::maintenance::Modules::load(&image)?;
                let computer = client.maintenance_target(&peer)?;
                Ok(Maintenance {
                    _image: image,
                    modules,
                    target: peer.fingerprint,
                    computer,
                    revision,
                })
            };
            let _ = tx.send(Event::Installed(Transition::Maintenance(prepare())));
        });
    }

    // Called after DispatchMessageW. The nested modal loop must be able to
    // borrow and repaint its owner without re-entering an existing App borrow.
    pub fn take_maintenance(&mut self) -> Option<impl FnOnce() -> io::Result<()> + use<>> {
        let ready = self.maintenance.take()?;
        let root = self.view.root.clone();
        if self.local.selection_revision != ready.revision
            || self
                .maintenance_peer()
                .is_none_or(|peer| peer.fingerprint != ready.target)
            || self
                .controller
                .as_ref()
                .is_none_or(|client| client.check_role().is_err())
            || !crate::presence::ready_for_trial()
            || !product().is_ok_and(|dir| !crate::presence::setup_pending(&root, &dir))
        {
            self.installed_busy = false;
            return None;
        }
        let owner = self.hwnd;
        let prefs = self.view.prefs;
        Some(move || {
            let result = ready
                .modules
                .show(owner, &root, &ready.computer, &ready.target, prefs);
            drop(ready._image);
            result
        })
    }

    pub fn installed_result(&mut self, change: Transition) {
        let error = match change {
            Transition::Maintenance(Ok(ready)) => {
                self.maintenance = Some(ready);
                return;
            }
            Transition::Maintenance(Err(_)) => Some("MaintUnavailable"),
            Transition::Support(Err(_)) => Some("AdminMaintenanceChangeFailedPrefix"),
            Transition::Sharing(Err(_)) => Some("WindowsSharingFailed"),
            Transition::Support(Ok(enabled)) => {
                if self.view.page == Page::Give {
                    self.view.status.preference_notice = Some(if enabled {
                        "AdminMaintenanceEnabledMessage"
                    } else {
                        "AdminMaintenanceDisabledMessage"
                    });
                }
                None
            }
            Transition::Sharing(Ok(())) => None,
        };
        self.finish_panel(error);
    }

    pub fn finish_panel(&mut self, error: Option<&'static str>) {
        self.installed_busy = false;
        self.next_presence = std::time::Instant::now();
        self.dirty = true;
        if let Some(key) = error
            && !self.closing
            && self.local.hidden_since.is_none()
        {
            let owner = self.hwnd as usize;
            let message = self.view.text(key);
            std::thread::spawn(move || warning(owner, message));
        }
    }

    pub fn permissions(&mut self, a: Action) {
        if self.installed_busy
            || self.view.page != Page::Give
            || self.closing
            || self.isolated
            || self.view_only
            || self.view.status.connecting
            || self.playback.is_some()
            || busy()
        {
            return;
        }
        let tx = self.tx.clone();
        match a {
            Action::Support if self.panel_allowed(Page::Give) => {
                let Some(client) = self.controller.clone() else {
                    return;
                };
                let root = self.view.root.clone();
                let previous = self.view.presence.support_enabled;
                self.view.status.preference_notice = None;
                self.installed_busy = true;
                self.view.presence.busy = true;
                std::thread::spawn(move || {
                    let result = checked_install(&root)
                        .and_then(|image| crate::support::change(&root, previous, &image, &client))
                        .map(|()| !previous);
                    let _ = tx.send(Event::Installed(Transition::Support(result)));
                });
            }
            Action::Sharing => {
                let Some(scope) = self.view.presence.scope.clone() else {
                    return;
                };
                let old = self.view.presence.sharing;
                let language = self.view.language.resolved().code().unwrap_or("en");
                let hwnd = self.hwnd as usize;
                self.installed_busy = true;
                self.view.presence.busy = true;
                std::thread::spawn(move || {
                    let result = confirm_sharing(hwnd as _, &scope, old, language);
                    let _ = tx.send(Event::Installed(Transition::Sharing(result)));
                });
            }
            _ => {}
        }
    }
}
fn confirm_sharing(hwnd: HWND, scope: &str, old: bool, language: &str) -> io::Result<()> {
    use crate::{draw::wide, presence::Presence};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let image = Installed::open()?;
    let status = Presence::read();
    if busy()
        || status.scope.as_deref() != Some(scope)
        || status.sharing != old
        || !rd_update_job::digest_id(scope)
        || !matches!(language, "en" | "es" | "fr")
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let file: Vec<_> = image.path.as_os_str().encode_wide().chain([0]).collect();
    let dir: Vec<_> = image
        .path
        .parent()
        .unwrap()
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let args = wide(&format!(
        "--windows-sharing {scope} {} {language}",
        if old { "off" } else { "on" }
    ));
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as _,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            hwnd,
            lpVerb: w!("runas"),
            lpFile: file.as_ptr(),
            lpParameters: args.as_ptr(),
            lpDirectory: dir.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        if ShellExecuteExW(&mut info) == 0 {
            if GetLastError() == ERROR_CANCELLED {
                return Ok(());
            }
            return Err(io::Error::last_os_error());
        }
        if info.hProcess.is_null() {
            return Err(io::ErrorKind::Other.into());
        }
        let mut code = 0;
        let ok = WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0
            && GetExitCodeProcess(info.hProcess, &mut code) != 0;
        CloseHandle(info.hProcess);
        if !ok || code > 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

fn verify_desktop() -> io::Result<()> {
    let path = std::env::current_exe()?;
    if cfg!(feature = "lab") || path != product()?.join("RemoteDebugger.Desktop.exe") {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let pin = option_env!("RD_PUBLISHER_PIN").ok_or(io::ErrorKind::Unsupported)?;
    rd_update_job::verify_pinned(&path, pin)?;
    let meta: serde_json::Value = serde_json::from_reader(rd_update_job::pin_file(
        &path.with_file_name("build-info.json"),
    )?)?;
    if meta["desktopSha256"] != rd_update_job::digest(rd_update_job::pin_file(&path)?)? {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

pub fn verify_build(pending: bool) -> io::Result<()> {
    let _locked_base = Installed::open()?;
    let path = std::env::current_exe()?;
    if pending {
        verify_desktop()?;
    } else {
        if cfg!(feature = "lab") {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let pin = option_env!("RD_PUBLISHER_PIN").ok_or(io::ErrorKind::Unsupported)?;
        rd_update_job::verify_pinned(&path, pin)?;
        rd_update_job::verify_pinned(&path.with_file_name("RemoteDebugger.Tray.exe"), pin)?;
    }
    crate::maintenance::verify(&path)?;
    rd_video::check_runtime()
}

pub fn forward_cli(args: &[String]) -> i32 {
    Installed::open()
        .and_then(|image| Command::new(&image.path).args(args).status())
        .ok()
        .and_then(|status| status.code())
        .unwrap_or(2)
}
