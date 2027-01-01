//! User-visible operations on a single, already authenticated Windows session.
//! The worker waits for the UI's explicit decision before sending any request.
use crate::{
    App, View,
    draw::wide,
    power_progress as panel,
    preferences::{Language, Preferences},
    presence::active_user,
    restart_dialog,
};
use rd_controller::{PowerOperation, PowerOutcome, PowerStage, Session};
use std::{
    io,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};
use windows_sys::{
    Win32::{
        Foundation::HWND,
        UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
    },
    core::w,
};

enum Source {
    Saved(PathBuf, String),
    Viewer(Session),
}

pub(super) struct Request {
    owner: HWND,
    source: Source,
    language: Language,
    dark: bool,
    restart: bool,
}

impl View {
    pub(super) fn power_available(&self) -> bool {
        self.allow_power
            && self.can_control
            && self.showing_controller_session()
            && self.viewer.tools
            && self.viewer.available.power
            && !self.viewer.sign_in
            && !self.viewer.phone
            && !self.viewer.view_only
            && !self.status.reconnecting
            && !self.status.ending
            && !self.status.connecting
            && !self.updates.active()
            && !self.files.transferring()
            && !self.chat.busy()
            && !self.modal
            && !self.device_modal()
            && !self.phone_modal()
    }
}

impl App {
    pub(super) fn take_power(&mut self) -> Option<Request> {
        let restart = self.pending_power.take()?;
        if self.isolated
            || self.local.separate
            || self.local.loopback
            || self.view_only
            || self.closing
            || self.installed_busy
            || self.minimized
            || self.local.hidden_since.is_some()
            || !self.view.power_available()
            || !active_user()
            || unsafe { GetForegroundWindow() } != self.hwnd
        {
            return None;
        }
        if !restart && self.view.viewer.available.restart_only {
            return None;
        }
        let source = Source::Viewer(self.playback.as_ref()?.session.clone());
        self.installed_busy = true;
        self.pause_video();
        Some(Request {
            owner: self.hwnd,
            source,
            language: self.view.language,
            dark: self.dark,
            restart,
        })
    }

    pub(super) fn finish_power(&mut self, result: io::Result<PowerOutcome>) {
        self.finish_panel(None);
        if self.playback.is_none() || self.closing || self.view.status.ending {
            return;
        }
        match &result {
            Ok(PowerOutcome::Ready) => self.report_event("restart_desktop_ready", None),
            Ok(PowerOutcome::ShutdownAccepted) => self.report_event("shutdown_accepted", None),
            Err(error) => self.report_event("power_operation_failed", Some(error)),
            _ => {}
        }
        match result {
            Ok(
                PowerOutcome::ShutdownAccepted
                | PowerOutcome::WaitStopped
                | PowerOutcome::ReleaseUnconfirmed,
            ) => self.session_closed(Ok(())),
            Ok(PowerOutcome::RestartRequested) => {
                // Windows may defer the reboot for an unsaved document. Keep
                // this session until Windows really starts shutting down.
                if let Some(p) = &mut self.playback {
                    p.restart_deadline = Some(Instant::now() + std::time::Duration::from_secs(90));
                }
                self.start_video();
            }
            Ok(PowerOutcome::Ready | PowerOutcome::ManualSignIn) => {
                self.view.files.reset();
                self.view.diagnostics = Default::default();
                self.init_viewer();
                self.start_video();
            }
            _ => self.start_video(),
        }
    }
}

pub fn restart_connected(root: &Path, machine: &str) -> io::Result<i32> {
    let prefs = Preferences::load(root);
    let request = Request {
        owner: null_mut(),
        source: Source::Saved(root.into(), machine.into()),
        language: prefs.language.resolved(),
        dark: prefs.theme.dark(),
        restart: true,
    };
    Ok(match request.run(|| true) {
        Ok(PowerOutcome::Ready | PowerOutcome::Cancelled) => 0,
        _ => 3,
    })
}

enum Event {
    Prepared(String),
    Stage(PowerStage),
    Finished(io::Result<PowerOutcome>),
}

struct Panel {
    owner: HWND,
    hwnd: HWND,
    quit: Option<i32>,
}
impl Drop for Panel {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            panel::update(self.hwnd, panel::CLOSE, 0, "");
        }
        unsafe {
            if crate::dialog::on_current_thread(self.owner) {
                EnableWindow(self.owner, 1);
            }
            if let Some(code) = self.quit {
                PostQuitMessage(code);
            }
        }
    }
}
impl Panel {
    fn pump(&mut self) {
        unsafe {
            let mut msg = MSG::default();
            for _ in 0..64 {
                if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) == 0 {
                    break;
                }
                if msg.message == WM_QUIT {
                    self.quit = Some(msg.wParam as i32);
                    return;
                }
                if IsDialogMessageW(self.hwnd, &msg) == 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            MsgWaitForMultipleObjectsEx(0, null(), 30, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

fn warning(owner: HWND, message: &str) {
    unsafe {
        MessageBoxW(
            owner,
            wide(message).as_ptr(),
            w!("Remote Debugger"),
            MB_ICONWARNING | MB_OK,
        );
    }
}

impl Request {
    pub(super) fn run(self, mut alive: impl FnMut() -> bool) -> io::Result<PowerOutcome> {
        let Request {
            owner,
            source,
            language,
            dark,
            restart,
        } = self;
        let cancel = Arc::new(AtomicBool::new(false));
        let expectation = language
            .text(if restart {
                "PowerManualReturn"
            } else {
                "PowerSessionEnds"
            })
            .into();
        let options = panel::Options {
            restart,
            language,
            dark,
            expectation,
        };
        let hwnd = panel::open(owner, options, cancel.clone());
        if hwnd.is_null() {
            warning(owner, language.text("MaintUnavailable"));
            return Err(io::Error::other("Power progress unavailable."));
        }
        let mut window = Panel {
            owner,
            hwnd,
            quit: None,
        };
        if !owner.is_null() {
            unsafe {
                EnableWindow(owner, 0);
            }
        }
        if !panel::update(hwnd, panel::SHOW, 0, "") {
            return Err(io::Error::last_os_error());
        }
        let (tx, rx) = mpsc::channel();
        let (decision, approval) = mpsc::channel();
        let worker_cancel = cancel.clone();
        let worker = std::thread::Builder::new()
            .name("power confirmation".into())
            .spawn(move || {
                let prepare = match source {
                    Source::Viewer(session) => PowerOperation::viewer(session, &worker_cancel),
                    Source::Saved(root, machine) => {
                        PowerOperation::saved(&root, &machine, &worker_cancel)
                    }
                };
                let result = prepare.and_then(|operation| {
                    if tx
                        .send(Event::Prepared(operation.machine().to_owned()))
                        .is_err()
                        || approval.recv() != Ok(true)
                    {
                        return Ok(PowerOutcome::Cancelled);
                    }
                    operation.confirmed(restart, &worker_cancel, |stage| {
                        if tx.send(Event::Stage(stage)).is_err() {
                            worker_cancel.store(true, Ordering::Release);
                        }
                    })
                });
                let _ = tx.send(Event::Finished(result));
            })?;
        let result = loop {
            window.pump();
            if window.quit.is_some() || !alive() || !panel::is_open(hwnd) {
                cancel.store(true, Ordering::Release);
            }
            let event = match rx.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    break Err(io::Error::other("Controller stopped."));
                }
            };
            match event {
                Event::Prepared(machine) => {
                    panel::update(hwnd, panel::HIDE, 0, "");
                    let approved = !cancel.load(Ordering::Acquire)
                        && active_user()
                        && alive()
                        && restart_dialog::confirm(owner, &machine, restart, language, dark)?
                        && active_user()
                        && alive()
                        && panel::update(hwnd, panel::SHOW, 0, "");
                    let _ = decision.send(approved);
                }
                Event::Stage(stage) => {
                    let deadline = |time: Instant| {
                        panel::now()
                            + time.saturating_duration_since(Instant::now()).as_millis() as i64
                    };
                    let (step, key) = match stage {
                        PowerStage::Countdown(end) => {
                            panel::update(hwnd, panel::COUNTDOWN, deadline(end), "");
                            (
                                1,
                                if restart {
                                    "RestartCountdown"
                                } else {
                                    "ShutdownCountdown"
                                },
                            )
                        }
                        PowerStage::Waiting(end) => {
                            panel::update(hwnd, panel::RECONNECT, deadline(end), "");
                            (2, "WaitingForManualSignIn")
                        }
                        PowerStage::SignIn => (3, "RestartSignInManually"),
                        PowerStage::Restoring => (4, "RestoringSupport"),
                    };
                    panel::update(hwnd, panel::STAGE, step, language.text(key));
                }
                Event::Finished(result) => break result,
            }
        };
        let _ = worker.join();
        if window.quit.is_none() && panel::is_open(hwnd) {
            let key = match &result {
                Ok(PowerOutcome::Ready) => Some("RestartDesktopReady"),
                Ok(PowerOutcome::ShutdownAccepted) => Some("PowerOffNotConfirmed"),
                _ => None,
            };
            if let Some(key) = key {
                panel::update(hwnd, panel::FINISH, 0, language.text(key));
                if owner.is_null() {
                    while panel::is_open(hwnd) && window.quit.is_none() {
                        window.pump();
                    }
                } else {
                    // A completed panel can stay open while the viewer resumes.
                    window.hwnd = null_mut();
                }
            } else {
                let key = match &result {
                    Ok(PowerOutcome::WaitStopped) => Some("IssuedRestartCannotBeUndone"),
                    Ok(PowerOutcome::ReleaseUnconfirmed) if restart => {
                        Some("RestartReleaseUnconfirmed")
                    }
                    Ok(PowerOutcome::ReleaseUnconfirmed) => Some("PowerOffNotConfirmed"),
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                        Some("ConnectionAccessDenied")
                    }
                    Err(error)
                        if !cancel.load(Ordering::Acquire)
                            && error.kind() == io::ErrorKind::NotFound =>
                    {
                        Some("ConnectBeforeAction")
                    }
                    Err(_) if !cancel.load(Ordering::Acquire) => Some("MaintUnavailable"),
                    _ => None,
                };
                if let Some(key) = key {
                    warning(hwnd, language.text(key));
                }
            }
        }
        result
    }
}
