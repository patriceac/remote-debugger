//! Visible support notices. The signed UI host is responsible for the session,
//! the tray affordance and the action handlers.
//! Nothing in this library can start, approve, control or end a session.
mod maintenance;
mod paint;
mod window;

use std::time::Duration;
pub use window::{Notice, pump};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Language {
    English,
    French,
    Spanish,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Connection announcement with View session and a 10-second countdown.
    Connected,
    /// Persistent details opened by the host, with End support and Dismiss.
    Details,
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub language: Language,
    pub dark: bool,
    pub mode: Mode,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Status {
    Failed = 0,
    Visible = 1,
    Dismissed = 2,
    Expired = 3,
    EndSupport = 4,
    ViewSession = 5,
}

const LIFETIME: Duration = Duration::from_secs(10);

/// A pending button click must survive the last timer tick. The host polls
/// and then closes the notice once it has the request in its own UI queue.
#[derive(Clone, Copy, Default)]
struct Pending {
    action: Option<Status>,
}
impl Pending {
    fn request(&mut self, action: Status) {
        if self.action != Some(Status::EndSupport) {
            self.action = Some(action);
        }
    }
    fn expired(&self, mode: Mode, elapsed: Duration) -> bool {
        elapsed >= LIFETIME && mode == Mode::Connected && self.action.is_none()
    }
}
