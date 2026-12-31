use crate::{draw::Rect, preferences::*, presence::Presence};
use std::path::PathBuf;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Give,
    Connection,
    Screen,
    Files,
    Processes,
    Diagnostics,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Page(Page),
    Take,
    Advanced,
    Power(bool),
    Settings,
    Row(usize),
    Refresh,
    AddPhone,
    UpdateAll,
    Connect,
    End,
    EndReceiving(rd_local_api::incoming::Share),
    DeviceMenu,
    Errors,
    Routing,
    Wake,
    WakeSettings,
    Phone(crate::phone::PhoneAction),
    Device(crate::devices::DeviceAction),
    ChatPanel(crate::chat::PanelAction),
    File(crate::file_browser::FileAction),
    Diagnostic(crate::diagnostics::ToolAction),
    Monitor,
    MonitorAt(usize),
    Input,
    Clipboard,
    Economy,
    Chat,
    Attention,
    Support,
    CloseSettings,
    Theme,
    Language,
    SetChoice(usize),
    FullScreen,
    Retry,
}
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
    pub reported_name: String,
    pub fleet_state: &'static str,
    pub fingerprint: String,
    pub android: bool,
    pub version: String,
    pub online: bool,
    pub sign_in_ready: bool,
    pub state: &'static str,
    pub route: String,
    pub last_seen: String,
    pub last_connection: String,
    pub message: String,
}
#[derive(Default, Clone)]
pub struct Roster {
    pub devices: Vec<Device>,
    pub selected: usize,
    pub first: usize,
    pub visible: usize,
    pub missing: Option<String>,
}
impl Roster {
    pub fn current(&self) -> Option<&Device> {
        self.devices.get(self.selected)
    }
    pub fn replace(&mut self, devices: Vec<Device>, preferred: Option<&str>) {
        let key = self
            .current()
            .map(|d| d.fingerprint.as_str())
            .or(self.missing.as_deref())
            .or(preferred);
        let selection = devices
            .iter()
            .position(|d| Some(d.fingerprint.as_str()) == key);
        // A disappearing row must not redirect Enter to a different machine.
        self.missing = key.filter(|_| selection.is_none()).map(str::to_owned);
        let sel = selection.unwrap_or_default();
        let manual_scroll = self.visible > 0
            && (self.selected < self.first || self.selected >= self.first + self.visible);
        let keep_position = manual_scroll
            && self.current().is_some_and(|d| {
                devices
                    .get(sel)
                    .is_some_and(|next| d.fingerprint == next.fingerprint)
            });
        self.devices = devices;
        if self.missing.is_some() {
            self.selected = self.devices.len();
            self.first = self
                .first
                .min(self.devices.len().saturating_sub(self.visible));
        } else if keep_position {
            self.first = self
                .first
                .min(self.devices.len().saturating_sub(self.visible));
            self.selected = sel;
        } else {
            self.select(sel)
        }
    }
    pub fn select(&mut self, n: usize) {
        self.missing = None;
        self.selected = n.min(self.devices.len().saturating_sub(1));
        self.reveal()
    }
    pub fn restore_ended_device(&mut self, fingerprint: &str) {
        self.selected = self
            .devices
            .iter()
            .position(|d| d.fingerprint == fingerprint)
            .unwrap_or(self.devices.len());
        self.missing = self.current().is_none().then(|| fingerprint.to_owned());
        self.reveal();
    }
    pub fn reveal(&mut self) {
        let count = self.visible.max(1);
        if self.current().is_none() {
            self.first = self.first.min(self.devices.len().saturating_sub(count));
            return;
        }
        self.first = self
            .first
            .min(self.devices.len().saturating_sub(count))
            .min(self.selected);
        if self.selected - self.first >= count {
            self.first = self.selected + 1 - count
        }
    }
    pub fn navigate(&mut self, key: u16) -> bool {
        let page = self.visible.max(1);
        self.select(match key {
            VK_DOWN | VK_NEXT | VK_PRIOR if self.current().is_none() => 0,
            VK_UP => self.selected.saturating_sub(1),
            VK_DOWN => self.selected + 1,
            VK_HOME => 0,
            VK_END => self.devices.len(),
            VK_PRIOR => self.selected.saturating_sub(page),
            VK_NEXT => self.selected + page,
            _ => return false,
        });
        true
    }
}
#[derive(Default)]
pub struct Status {
    last_take: Option<Page>,
    pub preference_notice: Option<&'static str>,
    pub message: String,
    pub connecting: bool,
    pub connected: bool,
    pub reconnecting: bool,
    pub ending: bool,
    pub refreshing: bool,
    pub streaming: bool,
    pub preview: bool,
    pub sleep_suspended: bool,
    pub route: String,
    pub subtitle: String,
    pub remote: String,
    pub remote_id: String,
}
impl Status {
    pub fn controller_state(&self) -> &'static str {
        match (self.connecting, self.connected, self.reconnecting) {
            (true, _, _) => "connecting",
            (_, false, _) => "idle",
            (_, _, true) => "reconnecting",
            _ => "connected",
        }
    }

    pub fn can_choose_device(&self) -> bool {
        !self.connecting && !self.connected && !self.ending
    }
}
#[derive(Default)]
pub struct ScrollPane {
    pub bounds: Rect,
    offset: i32,
    visible: std::ops::Range<usize>,
    controls: Vec<(Rect, Action)>,
}

pub struct View {
    pub root: PathBuf,
    pub prefs: Preferences,
    pub language: Language,
    pub machine: String,
    pub updates: crate::update_display::Updates,
    pub devices: crate::devices::Devices,
    pub phone: crate::phone::Phone,
    pub files: crate::file_browser::Files,
    pub diagnostics: crate::diagnostics::Diagnostics,
    pub viewer: crate::viewer::Viewer,
    pub chat: crate::chat::Chat,
    pub page: Page,
    pub can_control: bool,
    pub allow_power: bool,
    pub lan_only: bool,
    pub presence: Presence,
    pub roster: Roster,
    pub status: Status,
    pub advanced: bool,
    pub errors: bool,
    pub routing: bool,
    pub right_scroll: i32,
    pub give_scroll: i32,
    pub settings_ui: crate::settings::Settings,
    pub modal: bool,
    pub dropdown: Option<Action>,
    pub modal_offset: (i32, i32),
    pub areas: Vec<(Rect, Action)>,
    pub pane: ScrollPane,
    pub pointer: Option<Action>,
    pub pressed: Option<Action>,
    pub focus: Option<Action>,
    pub list_area: Rect,
    pub viewer_area: Rect,
    pub body_height: i32,
    pub full: bool,
}
impl View {
    pub fn is_connected_device(&self, d: &Device) -> bool {
        self.status.connected && !d.fingerprint.is_empty() && self.status.remote_id == d.fingerprint
    }
    pub fn connect_caption(&self) -> &'static str {
        match self.roster.current() {
            _ if self.status.connecting => "Connecting",
            Some(d) if self.is_connected_device(d) => "Connected",
            Some(d) if !d.online => "ConnectionRetry",
            Some(d) if d.sign_in_ready && !d.android => "ConnectionConnectSignIn",
            _ => "Connect",
        }
    }
    pub fn new(root: PathBuf, separate: bool) -> Self {
        let prefs = Preferences::load(&root);
        let presence = if separate {
            Presence::default()
        } else {
            Presence::for_user(&root)
        };
        Self {
            machine: std::env::var("COMPUTERNAME").unwrap_or_default(),
            root,
            prefs,
            language: prefs.language.resolved(),
            updates: Default::default(),
            devices: Default::default(),
            phone: Default::default(),
            files: Default::default(),
            diagnostics: Default::default(),
            viewer: Default::default(),
            chat: Default::default(),
            page: Page::Give,
            can_control: false,
            allow_power: false,
            lan_only: false,
            presence,
            roster: Roster::default(),
            status: Status::default(),
            advanced: false,
            errors: false,
            routing: false,
            right_scroll: 0,
            give_scroll: 0,
            settings_ui: Default::default(),
            modal: false,
            dropdown: None,
            modal_offset: (0, 0),
            areas: Vec::new(),
            pane: ScrollPane::default(),
            pointer: None,
            pressed: None,
            focus: None,
            list_area: Rect::default(),
            viewer_area: Rect::default(),
            body_height: 0,
            full: false,
        }
    }
    pub fn hit(&self, x: i32, y: i32) -> Option<Action> {
        self.areas
            .iter()
            .rev()
            .find(|(b, _)| b.contains(x, y))
            .map(|&(_, a)| a)
    }
    pub fn draw_pane(&mut self, bounds: Rect, clear: impl FnOnce(), paint: impl Fn(&mut Self)) {
        let first = self.areas.len();
        let undo_disabled = crate::accessibility::disabled_checkpoint();
        paint(self);
        // A resize or a collapsed section can shorten the page enough to hide its scrollbar.
        let offset = if self.page == Page::Give {
            &mut self.give_scroll
        } else {
            &mut self.right_scroll
        };
        if *offset > self.body_height {
            *offset = self.body_height;
            self.areas.truncate(first);
            undo_disabled();
            clear();
            paint(self);
        }
        self.clip_pane(first, bounds);
    }

    // Keep the full tab order, but expose only painted pixels to hit testing and MSAA.
    fn clip_pane(&mut self, start: usize, bounds: Rect) {
        let pane = &mut self.pane;
        pane.bounds = bounds;
        pane.offset = if self.page == Page::Give {
            self.give_scroll
        } else {
            self.right_scroll
        };
        pane.controls.clear();
        pane.controls.extend(self.areas.drain(start..));
        for &(r, action) in &pane.controls {
            let x = r.0.max(bounds.0);
            let y = r.1.max(bounds.1);
            let w = (r.0 + r.2).min(bounds.0 + bounds.2) - x;
            let h = (r.1 + r.3).min(bounds.1 + bounds.3) - y;
            if w > 0 && h > 0 {
                self.areas.push((Rect(x, y, w, h), action));
            } else {
                if self.pointer == Some(action) {
                    self.pointer = None;
                }
                if self.pressed == Some(action) {
                    self.pressed = None;
                }
                if self.focus == Some(action) {
                    self.focus = Some(Action::Page(self.page));
                }
            }
        }
        pane.visible = start..self.areas.len();
    }
    pub fn text(&self, key: &'static str) -> &'static str {
        self.language.text(key)
    }
    pub fn showing_controller_session(&self) -> bool {
        self.page != Page::Give && self.status.connected
    }
    pub fn take_page(&self) -> Page {
        if !self.status.connected || self.status.ending {
            return Page::Connection;
        }
        match self.status.last_take {
            Some(Page::Connection) => Page::Connection,
            Some(Page::Files) if self.viewer.files_allowed() => Page::Files,
            Some(page @ (Page::Processes | Page::Diagnostics)) if self.viewer.tools => page,
            _ => Page::Screen,
        }
    }
    pub fn show_give(&mut self, cancel_pairing: &std::sync::atomic::AtomicBool) {
        if self.page != Page::Give && self.status.connecting {
            cancel_pairing.store(true, std::sync::atomic::Ordering::Release);
        }
        self.set_page(Page::Give);
    }
    pub fn controller_finished(&mut self) {
        // A late connection or shutdown result belongs to Take control only.
        self.status.last_take = None;
        if self.page != Page::Give {
            self.set_page(Page::Connection);
        }
    }
    pub fn set_page(&mut self, page: Page) {
        if !self.can_control && page != Page::Give {
            return;
        }
        if page != Page::Give {
            self.status.last_take = Some(page);
        }
        if self.lan_only && page != Page::Connection {
            self.devices.take_lan_code();
        }
        self.dropdown = None;
        self.status.preference_notice = None;
        self.page = page;
        self.focus = None;
        self.pointer = None;
        self.pressed = None;
        self.give_scroll = 0;
        self.right_scroll = 0;
        self.areas.clear();
        self.pane = ScrollPane::default();
        self.roster.reveal();
    }
    pub fn focus_step(&mut self, previous: bool) {
        let pane = &self.pane;
        let use_pane = !pane.controls.is_empty()
            && pane.visible.end <= self.areas.len()
            && !self.modal
            && !self.device_modal()
            && !self.phone_modal();
        let mut stops: Vec<_> = self.areas.iter().map(|&(_, a)| a).collect();
        if use_pane {
            stops.splice(pane.visible.clone(), pane.controls.iter().map(|&(_, a)| a));
        }
        stops.retain(|&a| !matches!(a, Action::Row(i) if i != self.roster.selected));
        if stops.is_empty() {
            return;
        }
        let current = self.focus.or(Some(Action::Row(self.roster.selected)));
        let index = stops.iter().position(|&a| Some(a) == current);
        self.focus = Some(
            stops[match index {
                Some(i) if previous => (i + stops.len() - 1) % stops.len(),
                Some(i) => (i + 1) % stops.len(),
                None if previous => stops.len() - 1,
                None => 0,
            }],
        );
        if use_pane
            && let Some(&(r, _)) = pane.controls.iter().find(|(_, a)| Some(*a) == self.focus)
        {
            let bounds = pane.bounds;
            let shift = r.1 - r.1.clamp(bounds.1, bounds.1 + (bounds.3 - r.3).max(0));
            let offset = (pane.offset + shift).clamp(0, self.body_height);
            if self.page == Page::Give {
                self.give_scroll = offset;
            } else {
                self.right_scroll = offset;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changing_roles_cancels_only_pending_pairs_and_restores_available_pages() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut v = crate::accessibility::tests::test_view();
        let cancel = AtomicBool::new(false);
        v.status.connected = true;
        v.viewer.tools = true;
        v.status.last_take = Some(Page::Files);
        v.viewer.available.files = false;
        assert_eq!(v.take_page(), Page::Screen);
        v.viewer.available.files = true;
        assert_eq!(v.take_page(), Page::Files);
        for page in [
            Page::Connection,
            Page::Screen,
            Page::Files,
            Page::Processes,
            Page::Diagnostics,
        ] {
            v.set_page(page);
            assert!(v.showing_controller_session());
            v.show_give(&cancel);
            assert!(!v.showing_controller_session());
            assert!(!cancel.load(Ordering::Acquire));
            assert_eq!(v.take_page(), page);
        }
        v.viewer.tools = false;
        assert_eq!(v.take_page(), Page::Screen);
        v.status.connected = false;
        v.controller_finished();
        assert_eq!(v.page, Page::Give);
        assert_eq!(v.take_page(), Page::Connection);
        v.set_page(Page::Connection);
        v.status.connecting = true;
        v.show_give(&cancel);
        assert!(cancel.load(Ordering::Acquire));
        v.status.connecting = false;
        v.controller_finished();
        assert_eq!(v.page, Page::Give);
    }
    #[test]
    fn scrolled_buttons_cannot_intercept_the_header_or_footer() {
        let mut v = crate::accessibility::tests::test_view();
        let page = Action::Page(Page::Connection);
        v.areas = vec![
            (Rect(4, 120, 120, 44), page),
            (Rect(352, 50, 180, 34), Action::Connect),
            (Rect(352, 175, 180, 40), Action::Wake),
        ];
        v.focus = Some(Action::Connect);
        v.pressed = v.focus;
        v.clip_pane(1, Rect(360, 118, 180, 82));
        assert_eq!(v.hit(60, 130), Some(page));
        assert_eq!(v.hit(400, 60), None);
        assert_eq!(v.hit(356, 180), None);
        assert_eq!(v.hit(400, 199), Some(Action::Wake));
        assert_eq!(v.hit(400, 200), None);
        assert_eq!((v.focus, v.pressed), (Some(page), None));
        v.right_scroll = 0;
        v.body_height = 80;
        v.focus_step(true);
        assert_eq!((v.focus, v.right_scroll), (Some(Action::Wake), 15));
    }

    #[test]
    fn tab_reveals_offscreen_controls_without_leaking_into_modals() {
        let mut v = crate::accessibility::tests::test_view();
        v.set_page(Page::Give);
        let page = Action::Page(Page::Give);
        v.areas = vec![
            (Rect(4, 92, 120, 42), page),
            (Rect(360, 60, 120, 40), Action::Support),
            (
                Rect(360, 300, 120, 40),
                Action::EndReceiving(Default::default()),
            ),
        ];
        v.give_scroll = 40;
        v.body_height = 160;
        v.focus = Some(page);
        v.clip_pane(1, Rect(218, 100, 440, 140));
        v.focus_step(false);
        assert_eq!((v.focus, v.give_scroll), (Some(Action::Support), 0));
        v.focus_step(false);
        assert_eq!(
            (v.focus, v.give_scroll),
            (Some(Action::EndReceiving(Default::default())), 140)
        );
        v.modal = true;
        v.areas = vec![(Rect(0, 0, 100, 30), Action::CloseSettings)];
        v.focus = Some(Action::CloseSettings);
        v.focus_step(false);
        assert_eq!(v.focus, Some(Action::CloseSettings));
    }

    #[test]
    fn connection_caption_follows_identity_not_computer_name() {
        let mut v = crate::accessibility::tests::test_view();
        let first = Device {
            name: "Laptop".into(),
            fingerprint: "A".into(),
            online: true,
            sign_in_ready: true,
            ..Default::default()
        };
        let second = Device {
            fingerprint: "B".into(),
            ..first.clone()
        };
        v.roster.devices = vec![first.clone(), second.clone()];
        v.roster.select(0);
        assert_eq!(v.connect_caption(), "ConnectionConnectSignIn");
        v.status.connecting = true;
        assert_eq!(v.connect_caption(), "Connecting");
        v.status.connecting = false;
        v.status.connected = true;
        v.status.remote_id = first.fingerprint.clone();
        assert_eq!(v.connect_caption(), "Connected");
        assert!(!v.is_connected_device(&second));
        v.status.connected = false;
        v.roster.devices[0].online = false;
        assert_eq!(v.connect_caption(), "ConnectionRetry");
    }

    #[test]
    fn shorter_layout_discards_the_old_offset_and_hit_areas() {
        let mut v = crate::accessibility::tests::test_view();
        v.set_page(Page::Give);
        v.give_scroll = 60;
        v.draw_pane(
            Rect(218, 100, 440, 140),
            || {},
            |v| {
                v.body_height = 0;
                v.areas
                    .push((Rect(360, 170 - v.give_scroll, 120, 40), Action::Support));
            },
        );
        assert_eq!(v.give_scroll, 0);
        assert_eq!(v.hit(380, 115), None);
        assert_eq!(v.hit(380, 175), Some(Action::Support));
    }

    #[test]
    fn reconnect_follows_the_ended_device_across_rows_and_temporary_absence() {
        let mut status = Status::default();
        assert!(status.can_choose_device());
        status.connecting = true;
        assert!(!status.can_choose_device());
        status.connecting = false;
        status.connected = true;
        assert_eq!(status.controller_state(), "connected");
        status.reconnecting = true;
        assert_eq!(status.controller_state(), "reconnecting");
        assert!(!status.can_choose_device());
        status.reconnecting = false;
        assert_eq!(status.controller_state(), "connected");
        status.connected = false;
        status.ending = true;
        assert!(!status.can_choose_device());
        let mut roster = Roster {
            visible: 1,
            ..Default::default()
        };
        let rows: Vec<_> = ["other", "ended"]
            .into_iter()
            .map(|id| Device {
                fingerprint: id.to_owned(),
                ..Default::default()
            })
            .collect();
        roster.replace(rows.clone(), None);
        roster.restore_ended_device("ended");
        assert_eq!((roster.selected, roster.first), (1, 1));
        roster.replace(rows[..1].to_vec(), Some("other"));
        roster.select(0);
        roster.restore_ended_device("ended");
        assert!(roster.current().is_none());
        roster.replace(rows, None);
        assert_eq!(roster.current().unwrap().fingerprint, "ended");
    }
    #[test]
    fn enter_never_retargets_a_disappearing_row() {
        let mut r = Roster {
            visible: 4,
            ..Default::default()
        };
        let rows: Vec<_> = ["one", "two"]
            .into_iter()
            .map(|id| Device {
                fingerprint: id.to_owned(),
                ..Default::default()
            })
            .collect();
        r.replace(rows.clone(), Some("two"));
        r.replace(rows[..1].to_vec(), None);
        assert!(r.current().is_none());
        r.replace(rows.clone(), None);
        assert_eq!(r.current().unwrap().fingerprint, "two");
        r.replace(rows[..1].to_vec(), None);
        assert!(r.navigate(VK_DOWN));
        assert_eq!(r.current().unwrap().fingerprint, "one");
    }
    #[test]
    fn navigation_survives_refresh() {
        let mut r = Roster {
            visible: 4,
            ..Default::default()
        };
        let mut devices: Vec<_> = (0..12)
            .map(|i| Device {
                fingerprint: format!("{i}"),
                ..Default::default()
            })
            .collect();
        r.replace(devices.clone(), Some("3"));
        for key in [VK_DOWN, VK_DOWN, VK_DOWN, VK_UP, VK_NEXT] {
            assert!(r.navigate(key));
        }
        assert_eq!(r.selected, 9);
        assert!(r.first > 0);
        devices.reverse();
        r.replace(devices, None);
        assert_eq!(r.current().unwrap().fingerprint, "9");
        r.navigate(VK_END);
        assert_eq!(r.selected, 11);
        r.navigate(VK_PRIOR);
        assert_eq!(r.selected, 7);
        r.navigate(VK_HOME);
        assert_eq!(r.first, 0);
        r.replace(vec![], None);
        r.navigate(VK_END);
        assert!(r.current().is_none());
    }
}
