mod accessibility;
#[cfg(feature = "native-host")]
mod active_tray;
mod activity;
#[cfg(feature = "native-host")]
pub use active_tray::{ActiveTray, TrayAction};
#[cfg(feature = "native-host")]
pub use activity::Activity;
mod charts;
mod chat;
#[path = "../../mcp/src/client.rs"]
mod client;
mod clipboard;
mod connection;
mod devices;
#[cfg(feature = "native-host")]
pub use devices::incidents::AgentReports;
mod diagnostics;
pub mod dialog;
pub mod draw;
mod file_browser;
mod give;
mod icons;
mod input;
mod installed;
#[cfg(feature = "native-host")]
pub use installed::{busy as support_active, check_workspace};
mod local;
mod maintenance;
mod model;
mod phone;
mod playback;
mod power;
pub use power::restart_connected;
mod power_progress;
pub mod preferences;
mod presence;
mod restart_dialog;
pub use presence::{receiver_enabled, support_preference};
#[cfg(feature = "native-host")]
mod primary;
mod role;
#[cfg(feature = "native-host")]
pub use primary::{Primary, run_primary};
mod scroller;
mod settings;
#[cfg(feature = "native-host")]
mod shutdown;
#[cfg(feature = "native-host")]
pub use shutdown::{on_windows_ending, windows_ending};
mod support;
mod tray;
mod update_display;
mod viewer;
mod viewer_commands;
mod window;
use playback::Playback;
use std::sync::{Arc, atomic::AtomicBool};
mod workspace;

use crate::{model::*, preferences::Placement, presence::Presence};
use rd_controller::{CliGrant, Controller, Peer};
use std::{
    io,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

enum Event {
    Local(rd_local_api::Event),
    Chat(i64, chat::Reply),
    Phone(phone::PhoneResult),
    Device(devices::DeviceResult),
    Installed(installed::Transition),
    Diagnostic(i64, diagnostics::ToolResult),
    File(i64, file_browser::FileResult),
    Input(input::ResultEvent),
    ViewerCommand(viewer_commands::Reply),
    Clipboard(u64, clipboard::Reply),
    Viewer(i64, i64, viewer::Info),
    Discovery(
        u64,
        io::Result<(Vec<Peer>, Vec<rd_update_ui::DeviceUpdate>)>,
        Option<Box<rd_update_ui::Fleet>>,
    ),
    UpdateProgress(u64, io::Result<Vec<rd_update_ui::DeviceUpdate>>),
    FleetResult(Box<rd_update_ui::Fleet>),
    LocalDiscovery(io::Result<Vec<Peer>>),
    Connected(io::Result<rd_controller::Session>),
    StreamIdle(u64, playback::Confirmation),
    StreamStopped(u64, io::Result<()>),
    Ended(io::Result<()>),
}

struct App {
    selection_writer: devices::SelectionWriter,
    local: local::Local,
    tray: tray::Tray,
    full: viewer::Full,
    input: input::InputState,
    sharing: clipboard::Sharing,
    view: View,
    maintenance: Option<installed::Maintenance>,
    pending_power: Option<bool>,
    installed_busy: bool,
    hwnd: HWND,
    controller: Option<Controller>,
    role: role::Observer,
    active_peer: Option<Peer>,
    playback: Option<Playback>,
    cancel_connect: Arc<AtomicBool>,
    closing: bool,
    minimized: bool,
    peers: Vec<Peer>,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    next_refresh: Instant,
    next_presence: Instant,
    drag_scroll: Option<scroller::Drag>,
    isolated: bool,
    view_only: bool,
    dpi: u32,
    maximized: bool,
    placement: Placement,
    dark: bool,
    dirty: bool,
}
impl App {
    fn new(root: PathBuf, args: &[String]) -> Self {
        Self::with_profile(root, args, false, false)
    }

    fn with_profile(root: PathBuf, args: &[String], separate: bool, loopback: bool) -> Self {
        let view_only = args.iter().any(|a| a == "--view-only");
        let isolated = cfg!(feature = "lab") && args.iter().any(|a| a == "--offline-preview");
        let (tx, rx) = mpsc::channel();
        let placement = Placement::load(&root);
        #[cfg(feature = "lab")]
        let placement = if isolated && args.iter().any(|a| a == "--compact") {
            Placement {
                width: 1060,
                height: 720,
                maximized: false,
                ..placement
            }
        } else {
            placement
        };
        let mut view = View::new(root, separate);
        let controller = Controller::open_desktop(&view.root)
            .ok()
            .filter(|client| !loopback || client.lan_only());
        view.allow_power = !separate && !loopback && !view_only && !isolated;
        view.can_control = controller.is_some();
        view.lan_only = controller.as_ref().is_some_and(Controller::lan_only);
        let mut peers = vec![];
        if let Some(client) = &controller {
            if !loopback {
                peers = client.cached().unwrap_or_default();
            }
            peers.sort_by_cached_key(|p| p.name.to_uppercase());
            view.roster.replace(
                peers.iter().map(Device::from).collect(),
                client.selected().as_deref(),
            );
            if !args.iter().any(|a| a == "--give-control")
                && (!isolated || args.iter().any(|a| a == "--take-control"))
            {
                view.set_page(Page::Connection)
            }
        }
        #[cfg(feature = "lab")]
        if isolated {
            if args.iter().any(|a| a == "--fr") {
                view.language = preferences::Language::French;
            }
            if args.iter().any(|a| a == "--es") {
                view.language = preferences::Language::Spanish;
            }
            if args.iter().any(|a| a == "--light") {
                view.prefs.theme = preferences::Theme::Light;
            }
            if args.iter().any(|a| a == "--reference-online") {
                // Compare the same selected row without overwriting the user's saved device.
                if let Some(index) = args
                    .iter()
                    .find_map(|s| s.strip_prefix("--reference-index=")?.parse().ok())
                {
                    view.roster.select(index);
                }
                let selected = view.roster.selected;
                for (i, d) in view.roster.devices.iter_mut().enumerate() {
                    if i == 0 || i == selected {
                        d.online = true;
                        d.state = "ConnectionOnline";
                        d.last_seen = time::OffsetDateTime::now_utc()
                            .format(&time::format_description::well_known::Rfc3339)
                            .unwrap_or_default();
                    }
                }
            }
            if args.iter().any(|a| a == "--settings") {
                view.modal = true;
            }
            if args.iter().any(|a| a == "--viewer") {
                view.page = Page::Screen;
                view.status.connected = true;
                view.status.remote = "RD Test Fixture".into();
                view.status.route = "Direct LAN".into();
                view.viewer.tools = true;
                view.viewer.clipboard = true;
                view.viewer.input_allowed = true;
            }
        }
        let dark = view.prefs.theme.dark();
        Self {
            drag_scroll: None,
            view_only,
            maintenance: None,
            pending_power: None,
            installed_busy: false,
            selection_writer: Default::default(),
            local: local::Local::new(separate, loopback),
            tray: tray::Tray::default(),
            full: viewer::Full::default(),
            input: Default::default(),
            sharing: Default::default(),
            view,
            hwnd: std::ptr::null_mut(),
            controller,
            role: Default::default(),
            peers,
            tx,
            rx,
            active_peer: None,
            playback: None,
            cancel_connect: Arc::default(),
            closing: false,
            minimized: false,
            next_refresh: Instant::now(),
            next_presence: Instant::now() + Duration::from_secs(2),
            isolated,
            dpi: 96,
            maximized: placement.maximized,
            placement,
            dark,
            dirty: true,
        }
    }
    fn list_visible(&self) -> bool {
        !self.local.loopback
            && !self.minimized
            && !self.installed_busy
            && !self.view.modal
            && !self.closing
            && self.local.hidden_since.is_none()
            && self.view.page == Page::Connection
            && !self.view.status.connected
            && !self.view.status.connecting
            && !self.view.status.ending
            && !self.view.device_modal()
            && !self.view.phone_modal()
    }

    fn update_all(&mut self) {
        if !self.list_visible()
            || self.view.status.refreshing
            || self.view_only
            || self.isolated
            || self.local.separate
            || !self.view.can_control
            || !self.view.updates.can_update_all()
        {
            return;
        }
        let Some(client) = self.controller.clone() else {
            return;
        };
        let Some(fleet) = self.view.updates.fleet.as_mut() else {
            return;
        };
        if fleet.start(None).is_err() {
            return;
        }
        self.view.updates.checking = true;
        self.poll_fleet(client);
    }

    fn poll_fleet(&mut self, client: Controller) {
        let Some(mut fleet) = self.view.updates.fleet.take() else {
            return;
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            use rd_update_ui::Acknowledgment;
            let requests = fleet.poll(&client).unwrap_or_default();
            for check in requests {
                let Some(peer) = fleet.selected(check.fingerprint()) else {
                    continue;
                };
                let result = match client.request_update_check(peer, check.updater()) {
                    Ok(()) => Acknowledgment::Requested,
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        Acknowledgment::Rejected
                    }
                    Err(_) => Acknowledgment::NoReply,
                };
                fleet.acknowledge(check, result);
            }
            let _ = tx.send(Event::FleetResult(Box::new(fleet)));
        });
    }

    fn update_reports(
        client: &Controller,
        peers: &mut [Peer],
    ) -> io::Result<Vec<rd_update_ui::DeviceUpdate>> {
        rd_update_ui::observe_updates(
            client,
            peers,
            installed::product,
            option_env!("RD_PUBLISHER_PIN"),
        )
    }

    fn refresh(&mut self) {
        if self.isolated
            || self.local.loopback
            || self.installed_busy
            || self.view.status.refreshing
            || self.view.status.connecting
            || self.view.status.connected
            || self.view.status.ending
            || self.minimized
            || self.local.hidden_since.is_some()
            || self.view.page != Page::Connection
        {
            return;
        }
        if let Some(client) = self.controller.clone() {
            self.view.status.refreshing = true;
            self.next_refresh = Instant::now() + Duration::from_secs(300);
            // A manual or scheduled discovery supersedes a pending progress read.
            self.local.list_generation = self.local.list_generation.wrapping_add(1);
            let generation = self.local.list_generation;
            let tx = self.tx.clone();
            let read_only = self.view_only;
            let load_fleet = !read_only
                && !self.local.separate
                && !client.lan_only()
                && !self.view.updates.checking
                && self.view.updates.fleet.is_none();
            std::thread::spawn(move || {
                let devices = if read_only {
                    client.discover_read_only()
                } else {
                    client.refresh_desktop()
                };
                let result = devices.map(|mut peers| {
                    let reports = if peers.iter().any(|p| {
                        p.platform == "windows" && (p.independent_updater || p.hidden_service)
                    }) {
                        Self::update_reports(&client, &mut peers).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    (peers, reports)
                });
                let fleet = if load_fleet && result.is_ok() {
                    option_env!("RD_PUBLISHER_PIN")
                        .and_then(|pin| {
                            rd_update_ui::Fleet::installed(&installed::product().ok()?, pin).ok()
                        })
                        .map(Box::new)
                } else {
                    None
                };
                let _ = tx.send(Event::Discovery(generation, result, fleet));
            });
        }
    }
    fn tick(&mut self) {
        self.refresh_role();
        self.file_drop_target();
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Local(event) => self.dispatch(event),
                Event::Chat(id, r) => {
                    if self.local.generation == id {
                        self.chat_reply(r)
                    }
                }
                Event::Device(d) => self.device_reply(d),
                Event::Phone(r) => self.phone_reply(r),
                Event::Installed(change) => self.installed_result(change),
                Event::Diagnostic(id, result) => {
                    if self.local.generation == id {
                        self.tool_reply(result)
                    }
                }
                Event::File(id, result) => {
                    if self.local.generation == id {
                        self.file_reply(result)
                    }
                }
                Event::Input(input) => self.input_reply(input),
                Event::ViewerCommand(reply) => self.viewer_command_reply(reply),
                Event::Clipboard(e, r) => self.clipboard_reply(e, r),
                Event::Viewer(id, desktop, info) => self.viewer_reply(id, desktop, info),
                Event::Connected(result) => {
                    self.local.generation = self.local.generation.wrapping_add(1);
                    self.connected(if self.view.can_control {
                        result
                    } else {
                        Err(io::ErrorKind::PermissionDenied.into())
                    });
                    self.completed_pair()
                }
                Event::Ended(result) => {
                    let ok = result.is_ok();
                    self.session_closed(result);
                    self.completed_end(ok)
                }
                Event::StreamIdle(epoch, notice) => self.unchanged_frame(epoch, notice),
                Event::StreamStopped(epoch, result) => self.stream_stopped(epoch, result),
                Event::LocalDiscovery(result) => self.after_discovery(result),
                Event::FleetResult(mut fleet) => {
                    if !self.view.can_control || self.view.lan_only {
                        self.view.updates.checking = false;
                        continue;
                    }
                    for d in &mut self.view.roster.devices {
                        if let Some(peer) = fleet.selected(&d.fingerprint)
                            && peer.platform == "windows"
                            && peer.independent_updater
                            && peer.online
                            && d.online
                            && self.peers.iter().any(|original| {
                                original.fingerprint == peer.fingerprint
                                    && original.state != peer.state
                            })
                        {
                            d.fleet_state = rd_update_ui::state_key(&peer.state);
                            d.state = d.fleet_state;
                            d.message.clone_from(&peer.detail);
                            d.version.clone_from(&peer.version);
                        }
                    }
                    fleet.reconcile(
                        &self.peers,
                        self.active_peer.as_ref().map(|p| p.fingerprint.as_str()),
                    );
                    self.view.updates.checking = fleet.busy();
                    self.view.updates.fleet = Some(*fleet);
                    if !self.view.updates.checking {
                        self.next_refresh = Instant::now() + Duration::from_secs(10);
                    }
                }
                Event::UpdateProgress(generation, reports) => {
                    if generation != self.local.list_generation {
                        continue;
                    }
                    // A missed relay read is not a transition. Retry it without
                    // waking the other devices or replacing their statuses.
                    if let Ok(reports) = reports
                        && self.list_visible()
                    {
                        if self.view.apply_updates(reports) {
                            self.next_refresh = Instant::now();
                        }
                    } else {
                        self.view.updates.schedule_poll();
                    }
                }
                Event::Discovery(generation, result, fleet) => {
                    self.view.status.refreshing = false;
                    if generation != self.local.list_generation || !self.list_visible() {
                        self.next_refresh = Instant::now();
                        self.dirty = true;
                        continue;
                    }
                    match result {
                        Ok((mut rows, reports)) => {
                            rows.sort_by_cached_key(|p| p.name.to_uppercase());
                            let refreshed = rows.iter().map(Device::from).collect::<Vec<_>>();
                            if self.view.roster.devices.iter().any(|d| {
                                d.online
                                    && !d.android
                                    && !refreshed.iter().any(|peer| {
                                        peer.online && peer.fingerprint == d.fingerprint
                                    })
                            }) {
                                self.next_refresh = self
                                    .next_refresh
                                    .min(Instant::now() + Duration::from_secs(20));
                            }
                            let row_focused = matches!(self.view.focus, Some(Action::Row(_)));
                            self.view.roster.replace(refreshed, None);
                            if !self.view.updates.checking {
                                if let Some(fleet) = fleet {
                                    self.view.updates.fleet = Some(*fleet);
                                }
                                if let Some(fleet) = self.view.updates.fleet.as_mut() {
                                    fleet.reconcile(&rows, None);
                                }
                            }
                            self.peers = rows;
                            if row_focused {
                                self.view.focus = self
                                    .view
                                    .roster
                                    .current()
                                    .map(|_| Action::Row(self.view.roster.selected));
                            }
                            self.view.pointer = None;
                            self.view.pressed = None;
                            self.view.areas.clear();
                            self.view.apply_updates(reports);
                        }
                        Err(e) => {
                            self.view.status.message = e.to_string();
                            self.view.updates.schedule_poll();
                        }
                    }
                }
            }
            self.dirty = true;
        }
        self.local_tick();
        let restarts = self.view.updates.take_restarts();
        if !restarts.is_empty()
            && !self.view_only
            && let Some(client) = self.controller.clone()
        {
            std::thread::spawn(move || {
                for (id, seconds) in restarts {
                    if let Err(e) = client.record_restart(&id, seconds) {
                        eprintln!("Could not save update estimate: {:?}", e.kind());
                    }
                }
            });
        }
        self.viewer_tick();
        self.chat_tick();
        self.pointer_tick();
        self.device_tick();
        self.phone_tick();
        if self.view.page == Page::Connection && self.view.updates.animating() {
            self.dirty = true
        }
        self.sharing_tick();
        if self.view.page == Page::Files && self.view.files.transferring() {
            self.dirty = true
        }
        self.update_picture();
        if let Some(p) = &self.playback
            && !self.view.status.ending
            && let Err(e) = p.session.latest_heartbeat()
        {
            self.session_closed(Err(e));
        }
        if self.list_visible() && !self.isolated && !self.view.status.refreshing {
            let now = Instant::now();
            if self.view.updates.checking
                && self
                    .view
                    .updates
                    .fleet
                    .as_ref()
                    .and_then(rd_update_ui::Fleet::next_poll)
                    .is_some_and(|due| due <= now)
                && let Some(client) = self.controller.clone()
            {
                self.poll_fleet(client);
            } else if now >= self.next_refresh {
                self.refresh();
                self.dirty = true;
            } else if self.view.updates.start_poll(now)
                && let Some(client) = self.controller.clone()
            {
                // Only the signed roster reports. Never probe every receiver
                // or replace the live device list for a progress repaint.
                let generation = self.local.list_generation;
                let tx = self.tx.clone();
                let mut peers = self.peers.clone();
                std::thread::spawn(move || {
                    let reports = Self::update_reports(&client, &mut peers);
                    let _ = tx.send(Event::UpdateProgress(generation, reports));
                });
            }
        }
        if !self.local.separate && !self.local.receiver && Instant::now() >= self.next_presence {
            let mut presence = Presence::for_user(&self.view.root);
            presence.busy |= self.installed_busy;
            if presence != self.view.presence {
                self.view.presence = presence;
                self.dirty = true;
            }
            self.next_presence = Instant::now() + Duration::from_secs(2);
        }
    }
    fn remember(&mut self) {
        self.local.selection_revision = self.local.selection_revision.wrapping_add(1);
        if !self.isolated
            && !self.view_only
            && let Some(client) = self.controller.as_ref()
            && let Some(peer) = self.peers.get(self.view.roster.selected)
        {
            let (client, peer, tx) = (client.clone(), peer.clone(), self.tx.clone());
            let revision = self.local.selection_revision;
            if let Err(e) = self.selection_writer.queue(move || {
                if let Err(e) = client.remember(&peer) {
                    let _ = tx.send(Event::Device(devices::DeviceResult::SelectionFailed(
                        revision, e,
                    )));
                }
            }) {
                self.view.status.message = e.to_string()
            }
        }
        self.view.right_scroll = 0;
        self.view.focus = None;
    }
    fn key(&mut self, key: u16) {
        if self.view.phone_modal() {
            self.phone_key(key);
            return;
        }
        if self.view.page == Page::Connection && !self.view.modal && self.device_key(key) {
            return;
        }
        if !self.view.modal {
            if self.view.page == Page::Files && self.file_key(key) {
                return;
            }
            if matches!(self.view.page, Page::Diagnostics | Page::Processes) && self.tools_key(key)
            {
                return;
            }
        }
        if key == VK_ESCAPE && self.view.dropdown.take().is_some() {
            self.dirty = true;
            return;
        }
        if key == VK_F12
            && self.view.page == Page::Screen
            && unsafe {
                GetKeyState(VK_CONTROL as _) < 0
                    && (GetKeyState(VK_MENU as _) < 0 || GetKeyState(VK_SHIFT as _) < 0)
            }
        {
            self.set_fullscreen(!self.view.full);
            return;
        }
        if self.chat_key(key) {
            return;
        }
        if key == VK_TAB {
            self.view
                .focus_step(unsafe { GetKeyState(VK_SHIFT as i32) } < 0);
        } else if key == VK_ESCAPE && self.view.modal {
            if self.view.dropdown.take().is_none() {
                self.action(Action::CloseSettings)
            }
        } else if self.view.page == Page::Connection
            && !self.view.modal
            && self.view.status.can_choose_device()
            && matches!(self.view.focus, None | Some(Action::Row(_)))
            && self.view.roster.navigate(key)
        {
            self.remember()
        } else if key == VK_RETURN || key == VK_SPACE {
            if let Some(action) = self.view.focus {
                if let Action::Row(i) = action {
                    if !self.view.status.can_choose_device() {
                        return;
                    }
                    self.view.roster.select(i);
                    self.action(Action::Connect)
                } else {
                    self.action(action)
                }
            } else if self.view.modal {
                self.action(Action::CloseSettings)
            } else if self.view.page == Page::Connection && key == VK_RETURN {
                self.action(Action::Connect)
            }
        } else if key == VK_F5 && !self.view.modal && self.view.page == Page::Connection {
            self.action(Action::Refresh)
        }
        self.dirty = true
    }
    fn action(&mut self, action: Action) {
        if self.local.loopback
            && matches!(
                action,
                Action::AddPhone
                    | Action::Phone(_)
                    | Action::Wake
                    | Action::WakeSettings
                    | Action::Chat
                    | Action::ChatPanel(_)
            )
        {
            return;
        }
        if action == Action::End && !self.view.showing_controller_session() {
            return;
        }
        if self.view_only
            && matches!(
                action,
                Action::Support
                    | Action::Wake
                    | Action::WakeSettings
                    | Action::AddPhone
                    | Action::Phone(_)
                    | Action::Attention
                    | Action::Chat
                    | Action::ChatPanel(_)
            )
        {
            return;
        }
        if self.view.phone_modal() && !matches!(action, Action::Phone(_)) {
            return;
        }
        if self.view.modal
            && !matches!(
                action,
                Action::CloseSettings | Action::SetChoice(_) | Action::Theme | Action::Language
            )
        {
            return;
        }
        self.view.focus = None;
        let previous = self.view.page;
        if previous == Page::Screen && action != Action::Attention {
            self.release_keys()
        }
        match action {
            Action::FullScreen
            | Action::Input
            | Action::Clipboard
            | Action::Economy
            | Action::Monitor
            | Action::MonitorAt(_) => self.viewer_action(action),
            Action::Attention => self.viewer_attention(),
            Action::Chat => self.toggle_chat(),
            Action::ChatPanel(a) => self.chat_action(a),
            Action::Diagnostic(a) => self.tool_action(a),
            Action::File(a) => self.file_action(a),
            Action::Support => self.toggle_support(),
            Action::AddPhone | Action::Phone(_) => self.phone_action(action),
            Action::Connect => {
                if self.device_before_connect() {
                    if !self.view.lan_only {
                        self.remember();
                    }
                    self.connect_selected()
                }
            }
            Action::End => self.end_session(),
            Action::EndReceiving(share) => {
                if self.view.page == Page::Give
                    && self.view.presence.incoming == Some(share)
                    && !self.isolated
                {
                    share.request_end();
                    self.next_presence = Instant::now();
                }
            }
            Action::Retry => self.start_video(),
            Action::Page(Page::Give) => self.view.show_give(&self.cancel_connect),
            Action::Page(Page::Files) if !self.view.viewer.files_allowed() => return,
            Action::Page(p) => self.view.set_page(p),
            Action::Take => self.view.set_page(self.view.take_page()),
            Action::Advanced => self.view.advanced = !self.view.advanced,
            Action::Power(restart) => self.pending_power = Some(restart),
            Action::Row(i) => {
                if self.view.status.can_choose_device() {
                    self.view.roster.select(i);
                    self.remember();
                }
            }
            Action::Refresh => self.refresh(),
            a @ (Action::Settings
            | Action::CloseSettings
            | Action::Theme
            | Action::Language
            | Action::SetChoice(_)) => self.settings_action(a),
            a @ (Action::DeviceMenu
            | Action::Wake
            | Action::WakeSettings
            | Action::Errors
            | Action::Routing
            | Action::Device(_)) => self.device_action(a),
            Action::UpdateAll => self.update_all(),
        }
        if previous == Page::Screen && self.view.page != Page::Screen {
            self.set_fullscreen(false);
            self.pause_video()
        }
        if previous != Page::Screen && self.view.page == Page::Screen {
            self.start_video()
        }
        if previous != self.view.page {
            if previous == Page::Connection || self.view.page == Page::Connection {
                self.invalidate_discovery()
            }
            if self.view.page == Page::Files {
                self.file_open()
            } else if matches!(self.view.page, Page::Diagnostics | Page::Processes) {
                self.tools_open()
            }
        }
        self.dirty = true;
    }
    fn finish_close(&mut self) {
        self.close_phone();
        unsafe {
            PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
        }
    }

    fn request_exit(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        if self.playback.is_some() || self.view.status.connecting {
            self.end_session()
        } else {
            self.finish_close()
        }
    }
    fn scroll(&mut self, delta: i32, x: i32, y: i32) {
        if self.view.modal || self.view.device_modal() || self.view.phone_modal() {
            return;
        }
        if self.view.chat.open && matches!(self.view.hit(x, y), Some(Action::ChatPanel(_))) {
            self.chat_scroll(delta);
            return;
        }
        if self.view.page == Page::Files {
            self.file_scroll(delta)
        } else if matches!(self.view.page, Page::Diagnostics | Page::Processes) {
            self.tools_scroll(delta)
        } else if self.view.page == Page::Connection && self.view.list_area.contains(x, y) {
            let rows = &mut self.view.roster;
            rows.first = (rows.first as i32 - delta * 3)
                .clamp(0, rows.devices.len().saturating_sub(rows.visible) as i32)
                as usize;
        } else if self.view.page == Page::Connection {
            self.view.right_scroll =
                (self.view.right_scroll - delta * 72).clamp(0, self.view.body_height);
        } else if self.view.page == Page::Give {
            self.view.give_scroll =
                (self.view.give_scroll - delta * 72).clamp(0, self.view.body_height);
        }
        self.dirty = true;
    }
}

/// Run the same workspace on the signed host's entry STA. No command-line
/// switches or alternate profile paths are accepted during recovery.
#[cfg(feature = "embedded")]
pub fn run_recovery(root: &std::path::Path, controller_only: bool, silent: bool) -> io::Result<()> {
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
    };
    installed::check_workspace(root)?;
    // Keep DPI awareness scoped to the entry STA on every exit.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if previous.is_null() {
        return Err(io::Error::last_os_error());
    }
    let result = show_workspace(App::new(root.to_owned(), &[]), controller_only, silent);
    unsafe { SetThreadDpiAwarenessContext(previous) };
    result
}

fn show_workspace(mut app: App, controller_only: bool, silent: bool) -> io::Result<()> {
    if controller_only && !app.view.can_control {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if app.claim(silent)? {
        if !controller_only {
            app.restore_support();
        }
        window::run(app, |_, _| {})?;
    }
    Ok(())
}

pub fn run_standalone() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| {
        let arg = arg.to_ascii_lowercase();
        arg.starts_with("--trial-query")
            || arg.starts_with("--trial-support-settings")
            || arg.starts_with("--trial-maintenance-dialog")
            || arg.starts_with("--sync-support-preference")
    }) {
        std::process::exit(2);
    }
    let root = if cfg!(feature = "lab") && args.iter().any(|a| a == "--offline-preview") {
        let Some(appdata) = std::env::var_os("LOCALAPPDATA") else {
            std::process::exit(1)
        };
        PathBuf::from(appdata).join("RemoteDebugger")
    } else {
        let Ok(profile) = installed::user_root() else {
            std::process::exit(1)
        };
        profile
    };
    if !cfg!(feature = "lab") && args.iter().any(|a| a == "--offline-preview") {
        std::process::exit(2)
    }
    if args.first().is_some_and(|s| s == "cli") {
        rd_desktop_cli::console::attach();
        if let Some(code) = rd_desktop_cli::viewer::route(
            &args,
            &root,
            installed::check_workspace,
            |host, owner| {
                let image = rd_update_job::pin_file(&host.path)?;
                if rd_update_job::digest(&image)? != owner {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok((host.path.clone(), image))
            },
        ) {
            std::process::exit(code);
        }
        if args.len() == 2
            && matches!(
                args[1].as_str(),
                "verify-native-trial" | "verify-desktop-candidate"
            )
        {
            let proof = installed::verify_build(args[1] == "verify-desktop-candidate");
            if let Err(err) = proof {
                eprintln!("{err}");
                std::process::exit(1)
            }
            return;
        }
        if args.get(1).is_some_and(|a| a == "connected") {
            let loopback = args.iter().any(|a| a == "--loopback-only");
            let panel = !loopback && rd_local_api::installed_panel_running(VERSION);
            if args == ["cli", "connected", "--worker"] && !panel {
                std::process::exit(rd_desktop_cli::run_worker(&root));
            }
            let signed_host_scope = args
                .iter()
                .any(|a| matches!(a.as_str(), "--connection" | "--data-root" | "--worker"));
            if !loopback && (signed_host_scope || panel) {
                // Both peers must be the same signed image. Decide once,
                // before consuming stdin or attempting the command.
                std::process::exit(installed::forward_cli(&args));
            }
            let grant = if loopback {
                Ok(CliGrant::Missing)
            } else {
                Controller::cli_grant(&root)
            };
            let status =
                rd_local_api::run_connected_with_fallback(
                    &args,
                    rd_local_api::wake_self,
                    |request, cancel| {
                        if request["operation"] == "reports" {
                            return rd_desktop_cli::connected(&request, &root, &cancel).unwrap();
                        }
                        let failed = |code, message| {
                            rd_local_api::failure(
                                request["id"].as_str().unwrap_or_default(),
                                request["targetId"].as_str().unwrap_or_default(),
                                code,
                                message,
                            )
                        };
                        let grant = grant?;
                        match &grant {
                        CliGrant::Viewer(viewer) => return rd_desktop_cli::connected_for_viewer(
                            &request, &root, &cancel, viewer
                        ).unwrap_or_else(|| Ok(failed("unsupported",
                            "This operation is unavailable on the native trial session."))),
                        CliGrant::Missing => return Ok(failed("not_connected",
                            "An authenticated support session is required.")),
                        CliGrant::Saved(_) => {}
                    }
                        let changed =
                            || failed("target_changed", "Check the selected device again.");
                        let official = installed::Installed::open()?;
                        if Controller::cli_grant(&root)? != grant {
                            return Ok(changed());
                        }
                        let result = client::call(&official.path, None, &request, &cancel);
                        Ok(if Controller::cli_grant(&root)? == grant {
                            result
                        } else {
                            changed()
                        })
                    },
                );
            std::process::exit(status);
        }
        if let Some(status) = rd_desktop_cli::run(&args, &root) {
            std::process::exit(status)
        }
        std::process::exit(installed::forward_cli(&args))
    }
    let silent = args
        .iter()
        .any(|a| matches!(a.as_str(), "--machine-startup" | "--local-request"));
    let preview = cfg!(feature = "lab") && args.iter().any(|a| a == "--offline-preview");
    if !preview {
        let Ok(product) = installed::product() else {
            std::process::exit(1)
        };
        if args.iter().any(|a| a == "--update-transaction") {
            std::process::exit(2)
        }
        if presence::setup_pending(&root, &product) {
            if args.is_empty()
                && presence::active_user()
                && installed::Installed::open()
                    .and_then(|image| {
                        std::process::Command::new(&image.path)
                            .arg("--local-request")
                            .spawn()
                    })
                    .is_ok()
            {
                return;
            }
            std::process::exit(2)
        }
        if !silent && !presence::ready_for_trial() {
            std::process::exit(2)
        }
    }
    let controller_only = args == ["--controller"];
    if (args.is_empty() || controller_only) && rd_local_api::installed_panel_running(VERSION) {
        let activation = installed::Installed::open().and_then(|image| {
            std::process::Command::new(&image.path)
                .arg("--local-request")
                .spawn()
        });
        if activation.is_err() {
            std::process::exit(1)
        }
        return;
    }
    if let Err(e) = show_workspace(App::new(root, &args), controller_only, silent) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
