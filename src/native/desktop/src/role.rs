use crate::{App, Controller, Page, View};
use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime},
};

type Stamp = [Option<SystemTime>; 5];

#[derive(Default)]
pub(super) struct Observer {
    next: Option<Instant>,
    checked: Option<(Instant, Stamp)>,
    active: bool,
    // Keep an invalidated profile out of circulation. Opening a new runtime
    // instead could forget an in-memory revocation from the existing one.
    retired: Option<Controller>,
}

impl Observer {
    fn due(&mut self, now: Instant, active: bool, stamp: impl FnOnce() -> Stamp) -> bool {
        // The session already checks its role every 500 ms. Check immediately
        // when it finishes, including a failed pairing or lost heartbeat.
        let ended = std::mem::replace(&mut self.active, active) && !active;
        if !ended && self.next.is_some_and(|next| now < next) {
            return false;
        }
        self.next = Some(now + Duration::from_millis(500));
        let current = stamp();
        if !ended
            && self
                .checked
                .is_some_and(|(until, last)| now < until && last == current)
        {
            return false;
        }
        self.checked = Some((now + Duration::from_secs(30), current));
        true
    }

    fn stamp(root: &Path) -> Stamp {
        // As in UpdateAdminStore, the directory covers creation or removal of
        // the revocation marker. Timestamps only schedule a real role check.
        [
            "update-admin.dpapi",
            "internet.dpapi",
            "identity.pfx.dpapi",
            "support-enabled.json",
            "",
        ]
        .map(|name| root.join(name).metadata().and_then(|m| m.modified()).ok())
    }
}

impl View {
    fn leave_controller(&mut self) {
        self.can_control = false;
        self.lan_only = false;
        self.set_page(Page::Give);
        self.controller_finished();
        self.roster = Default::default();
        self.updates = Default::default();
        self.status.remote.clear();
        self.status.remote_id.clear();
        self.status.message.clear();
        self.status.route.clear();
        self.status.subtitle.clear();
        self.errors = false;
        self.routing = false;
    }
}

impl App {
    pub(super) fn refresh_role(&mut self) {
        let s = &self.view.status;
        let busy = s.connecting || s.connected || s.ending;
        if self.isolated
            || self.local.presence_only
            || self.closing
            || (self.controller.is_none() && (busy || self.local.discovering))
            || !self
                .role
                .due(Instant::now(), busy, || Observer::stamp(&self.view.root))
        {
            return;
        }
        if let Some(client) = &self.controller {
            if client.check_role().is_ok() {
                return;
            }
            self.role.retired = self.controller.take();
            self.cancel_connect.store(true, Ordering::Release);
            self.invalidate_discovery();
            self.local.generation = self.local.generation.wrapping_add(1);
            for (request, _) in self.local.pending_discovery.drain(..) {
                request.fail("access_denied", "Take control is unavailable on this PC.");
            }
            self.close_phone();
            self.view.leave_controller();
            self.sync_device_hints(); // Detach native tips before freeing their row text.
            self.view.devices = Default::default();
            self.peers.clear();
            self.active_peer = None;
            if self.playback.take().is_some() && !self.view.status.ending {
                // Same as a remote end. Drop the local channels without issuing
                // another command after the controller lost its role.
                self.session_closed(Ok(()));
            }
        } else {
            if !self.view.root.join("update-admin.dpapi").is_file()
                || self
                    .role
                    .retired
                    .as_ref()
                    .is_some_and(|c| !c.lan_only() && c.check_role().is_err())
            {
                return;
            }
            let Ok(client) = Controller::open_desktop(&self.view.root) else {
                return;
            };
            if self.local.loopback && !client.lan_only() {
                return;
            }
            self.role.retired = None;
            self.view
                .roster
                .replace(Vec::new(), client.selected().as_deref());
            self.view.lan_only = client.lan_only();
            self.controller = Some(client);
            self.view.can_control = true;
            // Stay on Give control. Discovery waits for explicit navigation.
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_changed_profiles_finished_sessions_and_an_idle_deadline() {
        let mut observer = Observer::default();
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut stamp = [None; 5];
        assert!(observer.due(start, false, || stamp));
        assert!(!observer.due(ms(499), false, || panic!("too early")));
        assert!(!observer.due(ms(500), false, || stamp));
        stamp[4] = Some(SystemTime::UNIX_EPOCH);
        assert!(observer.due(ms(1000), false, || stamp));
        assert!(!observer.due(ms(30500), false, || stamp));
        assert!(observer.due(ms(31000), false, || stamp));
        assert!(!observer.due(ms(31001), true, || stamp));
        assert!(observer.due(ms(31002), false, || stamp));
    }

    #[test]
    fn revoked_navigation_drops_selection_and_rejects_late_take_actions() {
        let mut v = crate::accessibility::tests::test_view();
        v.status.remote = "old peer".into();
        v.status.connected = true;
        v.set_page(Page::Screen);
        v.leave_controller();
        assert!(v.roster.devices.is_empty() && v.status.remote.is_empty());
        assert!(v.areas.is_empty() && v.focus.is_none());
        v.set_page(Page::Connection);
        v.controller_finished();
        assert_eq!(v.page, Page::Give);
    }
}
