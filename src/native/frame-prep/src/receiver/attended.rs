//! Visible, per-session support notices for the workspace and the registered
//! receiver. The local Stop action is bound to the displayed grant.
use crate::{application, deployment, wts};
use rd_desktop::{
    ActiveTray, Activity, TrayAction,
    preferences::{Language, Preferences},
};
use rd_notice::{Mode, Notice, Status, Style};
use serde::Deserialize;
use serde_json::Value;
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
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

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Quit,
    Clear,
    Show,
    Keep,
}

impl Report {
    fn action(
        &self,
        now: Instant,
        shown: Option<i64>,
        idle_since: &mut Option<Instant>,
        quit_when_idle: bool,
    ) -> Action {
        if !self.current {
            return Action::Quit;
        }
        if !quit_when_idle || self.paired || self.busy {
            *idle_since = None;
        } else if now.saturating_duration_since(*idle_since.get_or_insert(now))
            >= Duration::from_secs(10)
        {
            return Action::Quit;
        }
        if !self.paired || self.started <= 0 {
            Action::Clear
        } else if shown == Some(self.started) {
            Action::Keep
        } else if self.connected && self.ready && !self.updating {
            Action::Show
        } else {
            Action::Clear
        }
    }
}

/// Registered receivers exit after a short idle period. The workspace keeps
/// listening, but uses the same notice, activity lease and per-session stop.
#[derive(Default)]
pub(crate) struct SessionNotice {
    idle_since: Option<Instant>,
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
        let action = report.action(
            Instant::now(),
            self.visible.as_ref().map(|(id, _)| *id),
            &mut self.idle_since,
            quit_when_idle,
        );
        if action == Action::Quit {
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
        if action != Action::Keep {
            self.visible = None;
        }
        if action == Action::Show {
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
        let now = Instant::now();
        let mut idle = None;
        let mut report: Report = serde_json::from_value(json!({
            "current":true,"paired":false,"busy":false,"connected":false,
            "ready":true,"updating":false,"started":0
        }))
        .unwrap();
        assert_eq!(report.action(now, None, &mut idle, true), Action::Clear);
        let later = now + Duration::from_secs(10);
        assert_eq!(report.action(later, None, &mut idle, true), Action::Quit);
        assert_eq!(report.action(later, None, &mut idle, false), Action::Clear);
        report.paired = true;
        report.started = 4;
        assert_eq!(report.action(later, None, &mut idle, true), Action::Clear);
        report.connected = true;
        assert_eq!(report.action(later, None, &mut idle, true), Action::Show);
        assert_eq!(report.action(later, Some(4), &mut idle, true), Action::Keep);
        report.started = 7;
        assert_eq!(report.action(later, Some(4), &mut idle, true), Action::Show);
        report.paired = false;
        assert_eq!(
            report.action(later, Some(7), &mut idle, true),
            Action::Clear
        );
        report.current = false;
        assert_eq!(report.action(later, None, &mut idle, false), Action::Quit);
    }
}
