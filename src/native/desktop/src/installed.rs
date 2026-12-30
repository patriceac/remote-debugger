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
    let mut raw = std::ptr::null_mut();
    unsafe {
        if SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, std::ptr::null_mut(), &mut raw) < 0
            || raw.is_null()
        {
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
    preferences::Language,
};
use std::process::{Command, Stdio};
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
#[derive(PartialEq)]
pub enum Dialog {
    Support,
    Maintenance(String),
}
impl Dialog {
    fn failure(&self) -> &'static str {
        match self {
            Self::Support => "AdminMaintenanceChangeFailedPrefix",
            Self::Maintenance(_) => "MaintUnavailable",
        }
    }
}
pub enum Transition {
    Workspace(io::Result<Installed>, Dialog),
    Refresh(io::Result<()>),
}
impl Installed {
    /// Only show the original locally installed, protected settings surface.
    /// No action, installer, account, permission, or connection is passed.
    pub fn show(&self, dialog: Dialog, language: Language) -> io::Result<()> {
        if self.launch_panel(&dialog).is_ok() {
            return Ok(());
        }
        // The signed host rechecks the account, install and GUI mutex.
        // A failed recheck must not leave the operator with a vanished app.
        // Reopen only the originating page. Never retry a settings action.
        let page = if dialog == Dialog::Support {
            "--give-control"
        } else {
            "--take-control"
        };
        let restored = Command::new(std::env::current_exe()?).arg(page).spawn();
        warning(0, language.text(dialog.failure()));
        restored.map(|_| ())
    }
    fn launch_panel(&self, dialog: &Dialog) -> io::Result<()> {
        let mut cmd = Command::new(&self.path);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(dir) = self.path.parent() {
            cmd.current_dir(dir);
        }
        match dialog {
            Dialog::Support => {
                cmd.arg("--trial-support-settings");
            }
            Dialog::Maintenance(id) if rd_update_job::digest_id(id) => {
                cmd.arg("--trial-maintenance-dialog").arg(id);
            }
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
        let mut child = cmd.spawn()?;
        // Wait just through the startup checks, not through the modal dialog.
        for _ in 0..50 {
            if let Some(code) = child.try_wait()? {
                return if code.success() {
                    Ok(())
                } else {
                    Err(io::Error::other("Panel startup failed."))
                };
            }
            if rd_local_api::installed_panel_running(crate::model::VERSION) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Ok(())
    }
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
    fn approved_dialog(&self, page: Page) -> Option<Dialog> {
        if self.isolated
            || self.view_only
            || !self.view.can_control
            || self.view.status.connecting
            || self.playback.is_some()
            || self.view.page != page
            || self.closing
            || self.view.modal
            || self.view.phone_modal()
            || self.local.hidden_since.is_some()
            || self.view.status.ending
            || !self.local.pending_discovery.is_empty()
            || busy()
        {
            return None;
        }
        match page {
            Page::Give => Some(Dialog::Support),
            Page::Connection => {
                let d = self.view.roster.current()?;
                let peer = self.peers.get(self.view.roster.selected)?;
                (!d.android
                    && d.fingerprint == peer.fingerprint
                    && rd_update_job::digest_id(&d.fingerprint)
                    && self.controller.as_ref()?.may_manage(peer))
                .then(|| Dialog::Maintenance(d.fingerprint.clone()))
            }
            _ => None,
        }
    }
    pub fn open_installed_workspace(&mut self, page: Page) {
        if self.installed_busy {
            return;
        }
        let Some(dialog) = self.approved_dialog(page) else {
            return;
        };
        self.installed_busy = true;
        self.invalidate_discovery();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Event::Installed(Transition::Workspace(
                Installed::open(),
                dialog,
            )));
        });
    }
    pub fn installed_result(&mut self, change: Transition) {
        self.installed_busy = false;
        let message = match change {
            Transition::Workspace(Ok(image), dialog)
                if self.approved_dialog(self.view.page).as_ref() == Some(&dialog) =>
            {
                self.handoff = Some((image, dialog));
                self.closing = true;
                self.finish_close();
                return;
            }
            Transition::Workspace(Ok(_), _) => return,
            Transition::Workspace(Err(_), dialog) => self.view.text(dialog.failure()),
            Transition::Refresh(Err(_)) => self.view.text("WindowsSharingFailed"),
            Transition::Refresh(Ok(())) => {
                self.next_presence = std::time::Instant::now();
                return;
            }
        };
        self.next_presence = std::time::Instant::now();
        if !self.closing && self.local.hidden_since.is_none() {
            let owner = self.hwnd as usize;
            std::thread::spawn(move || warning(owner, message));
        }
    }
    pub fn permissions(&mut self, a: Action) {
        if self.installed_busy
            || self.closing
            || self.isolated
            || self.view.status.connecting
            || self.playback.is_some()
            || busy()
        {
            return;
        }
        match a {
            Action::Support if self.view.can_control => self.open_installed_workspace(Page::Give),
            Action::Sharing => {
                let Some(scope) = self.view.presence.scope.clone() else {
                    return;
                };
                let old = self.view.presence.sharing;
                let language = self.view.language.resolved().code().unwrap_or("en");
                let hwnd = self.hwnd as usize;
                self.installed_busy = true;
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let result = confirm_sharing(hwnd as _, &scope, old, language);
                    let _ = tx.send(Event::Installed(Transition::Refresh(result)));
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

pub fn verify_build(pending: bool) -> io::Result<()> {
    let _locked_base = Installed::open()?;
    let pin = option_env!("RD_PUBLISHER_PIN").ok_or(io::ErrorKind::Unsupported)?;
    if cfg!(feature = "lab") {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let path = std::env::current_exe()?;
    rd_update_job::verify_pinned(&path, pin)?;
    if pending {
        if path != product()?.join("RemoteDebugger.Desktop.exe") {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let meta: serde_json::Value = serde_json::from_reader(rd_update_job::pin_file(
            &path.with_file_name("build-info.json"),
        )?)?;
        if meta["desktopSha256"] != rd_update_job::digest(rd_update_job::pin_file(&path)?)? {
            return Err(io::ErrorKind::InvalidData.into());
        }
    } else {
        rd_update_job::verify_pinned(&path.with_file_name("RemoteDebugger.Tray.exe"), pin)?;
    }
    rd_video::check_runtime()
}

pub fn forward_cli(args: &[String]) -> i32 {
    Installed::open()
        .and_then(|image| Command::new(&image.path).args(args).status())
        .ok()
        .and_then(|status| status.code())
        .unwrap_or(2)
}
