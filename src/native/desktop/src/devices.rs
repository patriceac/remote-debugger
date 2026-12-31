//! Device-specific controls for the existing Take control page. Settings
//! use the selected fingerprint, never the displayed name or a row index.
use crate::{
    App, Event, clipboard,
    draw::*,
    model::*,
    window::text_fields::{Undo, edit_chord},
};
use rd_controller::{DeviceOptions, Peer, RosterChange, WakeSettings};
use serde_json::Value;
use std::{
    io,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::GdiPlus::{
        GdipCreateFromHDC, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics,
        GdipFillRectangleI,
    },
    UI::Input::KeyboardAndMouse::*,
    UI::WindowsAndMessaging::{IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Field {
    Nickname,
    Direct,
    Mac,
    Destination,
    Port,
    Address,
    PairCode,
}
impl Field {
    fn limit(self) -> usize {
        match self {
            Self::Nickname => 28,
            Self::Direct => 259,
            Self::Mac => 17,
            Self::Destination => 253,
            Self::Port => 5,
            Self::Address => 15,
            Self::PairCode => 6,
        }
    }
    fn placeholder(self) -> &'static str {
        match self {
            Self::Mac => "00:11:22:33:44:55",
            Self::Destination => "192.168.1.255",
            Self::Direct => "hostname[:port]",
            _ => "",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceAction {
    Edit(Field),
    Save(Field),
    Cancel,
    SaveWake,
    Step(i8),
    Maintenance,
    Remove,
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
enum Overlay {
    #[default]
    None,
    Menu,
    Wake,
    ConfirmRemove,
    Removing,
}

impl Overlay {
    fn pending_removal(self) -> bool {
        matches!(self, Self::ConfirmRemove | Self::Removing)
    }
}

#[derive(Default)]
struct Edit {
    value: String,
    caret: usize,
    anchor: usize,
    high: Option<u16>,
    undo: Undo,
}
impl Edit {
    fn set(&mut self, text: &str) {
        self.undo = Undo::default();
        self.value = text.to_owned();
        self.caret = self.value.len();
        self.anchor = self.caret;
        self.high = None;
    }
    fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.value.len();
        self.high = None;
    }
    fn selection(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    fn insert(&mut self, field: Field, text: &str) {
        let range = self.selection();
        let used = self.value[..range.start].encode_utf16().count()
            + self.value[range.end..].encode_utf16().count();
        let mut left = field.limit().saturating_sub(used);
        let mut part = String::new();
        for ch in text.chars() {
            if ch.is_control()
                || (matches!(field, Field::Port | Field::PairCode) && !ch.is_ascii_digit())
            {
                continue;
            }
            if left < ch.len_utf16() {
                break;
            }
            left -= ch.len_utf16();
            part.push(ch);
        }
        if part.is_empty() && (!text.is_empty() || range.is_empty()) {
            return;
        }
        self.undo
            .remember(&self.value, self.caret, self.anchor, &part);
        self.caret = range.start + part.len();
        self.anchor = self.caret;
        self.value.replace_range(range, &part);
    }
    fn input(&mut self, field: Field, unit: u16) {
        if let Some(value) = character(&mut self.high, unit) {
            self.insert(field, &value);
        }
    }
    fn move_to(&mut self, key: u16, ctrl: bool, extend: bool, field: Field) {
        let (left, right) =
            crate::diagnostics::text_steps(&self.value, self.caret, self.anchor, ctrl, extend);
        let next = match key {
            VK_Z if ctrl => {
                self.high = None;
                self.undo
                    .swap(&mut self.value, &mut self.caret, &mut self.anchor);
                return;
            }
            VK_LEFT => left,
            VK_RIGHT => right,
            VK_HOME => 0,
            VK_END => self.value.len(),
            VK_BACK | VK_DELETE => {
                if self.selection().is_empty() {
                    self.anchor = if key == VK_BACK { left } else { right };
                }
                self.insert(field, "");
                return;
            }
            _ => return,
        };
        self.caret = next;
        if !extend {
            self.anchor = next;
        }
    }
}

fn character(high: &mut Option<u16>, unit: u16) -> Option<String> {
    if (0xd800..=0xdbff).contains(&unit) {
        *high = Some(unit);
        return None;
    }
    match high.take() {
        Some(hi) if (0xdc00..=0xdfff).contains(&unit) => String::from_utf16(&[hi, unit]),
        _ => String::from_utf16(&[unit]),
    }
    .ok()
}

#[derive(Default)]
struct TypeSelect {
    prefix: String,
    selected: String,
    until: Option<Instant>,
    high: Option<u16>,
}

impl TypeSelect {
    fn select(&mut self, roster: &mut Roster, unit: u16, now: Instant) -> bool {
        let selected = roster.current().map_or("", |r| r.fingerprint.as_str());
        if self.until.is_none_or(|t| t <= now) || selected != self.selected {
            *self = Self::default();
            selected.clone_into(&mut self.selected);
        }
        self.until = Some(now + Duration::from_secs(1));
        let Some(ch) = character(&mut self.high, unit) else {
            return false;
        };
        let ch = ch.to_uppercase();
        // A repeated initial cycles through names. Further letters narrow
        // the search from the selected identity, even after a roster reorder.
        let extend = !self.prefix.is_empty() && ch != self.prefix;
        let prefix = if extend {
            format!("{}{ch}", self.prefix)
        } else {
            ch
        };
        let first = if roster.current().is_some() {
            roster.selected + usize::from(!extend)
        } else {
            0
        };
        let count = roster.devices.len();
        let Some(index) = (first..first + count)
            .map(|i| i % count)
            .find(|&i| roster.devices[i].name.to_uppercase().starts_with(&prefix))
        else {
            return false;
        };
        self.prefix = prefix;
        self.selected = roster.devices[index].fingerprint.clone();
        roster.select(index);
        true
    }
}

#[derive(Default)]
pub struct Devices {
    search: TypeSelect,
    pub(super) hints: Vec<(Rect, Vec<u16>)>,
    tips: RowTips,
    fingerprint: String,
    approved: bool,
    loading: bool,
    loaded: bool,
    revision: u64,
    reload_at: Option<Instant>,
    wake_busy: bool,
    overlay: Overlay,
    fields: [Edit; 7],
    settings: DeviceOptions,
    suggested_mac: String,
    errors: Vec<Value>,
    wake_error: Option<&'static str>,
}

#[derive(Default)]
struct RowTips {
    window: HWND,
    dpi: u32,
    rows: Vec<(Rect, Vec<u16>)>,
}

impl App {
    pub(super) fn sync_device_hints(&mut self) {
        let view = &mut self.view;
        if view.page != Page::Connection
            || view.modal
            || view.phone_modal()
            || view.device_modal()
            || self.minimized
            || self.local.hidden_since.is_some()
            || self.closing
            || self.isolated
        {
            view.devices.hints.clear();
        }
        view.devices.set_tips(self.hwnd, self.dpi);
    }
}

impl Devices {
    pub(super) fn take_lan_code(&mut self) -> String {
        std::mem::take(&mut self.fields[Field::PairCode as usize]).value
    }

    pub(super) fn lan_address(&self) -> &str {
        self.fields[Field::Address as usize].value.trim()
    }

    fn set_tips(&mut self, owner: HWND, dpi: u32) {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::{Controls::*, WindowsAndMessaging::*};
        let Devices { tips, hints, .. } = self;
        if tips.dpi == dpi && tips.rows == *hints {
            return;
        }
        // The workspace owns this native popup. Keep the UTF-16 buffers
        // alive until the old tools are gone, including on scroll or resize.
        unsafe {
            if !tips.window.is_null() {
                DestroyWindow(tips.window);
            }
            *tips = RowTips {
                rows: std::mem::take(hints),
                dpi,
                ..Default::default()
            };
            if tips.rows.is_empty()
                || InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                    dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                    dwICC: ICC_BAR_CLASSES,
                }) == 0
            {
                return;
            }
            tips.window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                TOOLTIPS_CLASSW,
                null(),
                WS_POPUP | TTS_NOPREFIX,
                0,
                0,
                0,
                0,
                owner,
                null_mut(),
                null_mut(),
                null(),
            );
            if tips.window.is_null() {
                return;
            }
            for (index, (bounds, text)) in tips.rows.iter_mut().enumerate() {
                let tool = TTTOOLINFOW {
                    // This desktop shares the original manifest. Comctl32 v5
                    // rejects the v6-only lpReserved tail of TTTOOLINFOW.
                    cbSize: std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32,
                    hwnd: owner,
                    uFlags: TTF_SUBCLASS | TTF_TRANSPARENT,
                    uId: index + 1,
                    rect: bounds.scaled(dpi),
                    lpszText: text.as_mut_ptr(),
                    ..Default::default()
                };
                SendMessageW(tips.window, TTM_ADDTOOLW, 0, (&raw const tool) as isize);
            }
        }
    }
}

// A single replaceable pending selection and at most one write in flight.
// The UI never waits for the profile read, DPAPI, or disk flush.
type SelectionSave = Box<dyn FnOnce() + Send>;
#[derive(Default)]
pub(crate) struct SelectionWriter {
    pending: Arc<Mutex<Option<SelectionSave>>>,
    worker: Option<(mpsc::SyncSender<()>, JoinHandle<()>)>,
}
impl SelectionWriter {
    pub(crate) fn queue(&mut self, save: impl FnOnce() + Send + 'static) -> io::Result<()> {
        if self.worker.is_none() {
            let pending = self.pending.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            let worker = std::thread::Builder::new()
                .name("RD device selection".into())
                .spawn(move || {
                    while rx.recv().is_ok() {
                        // Closing the sender ends the debounce immediately and drains the last selection.
                        while rx.recv_timeout(Duration::from_millis(120)).is_ok() {}
                        let job = pending.lock().unwrap().take();
                        if let Some(save) = job {
                            save();
                        }
                    }
                })?;
            self.worker = Some((tx, worker));
        }
        *self.pending.lock().unwrap() = Some(Box::new(save));
        match self.worker.as_ref().unwrap().0.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}
impl Drop for SelectionWriter {
    fn drop(&mut self) {
        if let Some((tx, worker)) = self.worker.take() {
            drop(tx);
            let _ = worker.join();
        }
    }
}

pub enum DeviceResult {
    SelectionFailed(u64, io::Error),
    Loaded {
        fingerprint: String,
        revision: u64,
        settings: io::Result<DeviceOptions>,
        errors: Vec<Value>,
    },
    Wake {
        fingerprint: String,
        result: io::Result<()>,
    },
    Confirmed {
        selected: Box<Peer>,
        revision: u64,
        accepted: bool,
    },
    Removed(io::Result<RosterChange>),
}

fn same_selection(selected: &Peer, current: Option<&Peer>) -> bool {
    current.is_some_and(|p| {
        p.fingerprint == selected.fingerprint
            && p.name == selected.name
            && p.platform == selected.platform
    })
}

fn action(value: DeviceAction) -> Action {
    Action::Device(value)
}
fn edit(field: Field) -> Action {
    action(DeviceAction::Edit(field))
}
fn focus_field(focus: Option<Action>) -> Option<Field> {
    if let Some(Action::Device(DeviceAction::Edit(field))) = focus {
        Some(field)
    } else {
        None
    }
}

impl Devices {
    fn pending_direct(&self, selected: &Peer) -> bool {
        self.loaded
            && self.fingerprint == selected.fingerprint
            && self.fields[Field::Direct as usize].value != self.settings.direct
    }

    fn set_wake(&mut self) {
        let wake = self.settings.wake.as_ref();
        self.fields[Field::Mac as usize].set(
            wake.map(|w| w.mac_address.as_str())
                .unwrap_or(&self.suggested_mac),
        );
        self.fields[Field::Destination as usize]
            .set(wake.map(|w| w.destination.as_str()).unwrap_or(""));
        self.fields[Field::Port as usize].set(&wake.map_or(9, |w| w.port).to_string());
        self.wake_error = None;
    }
    fn install(&mut self, settings: DeviceOptions) {
        self.fields[Field::Nickname as usize].set(&settings.nickname);
        self.fields[Field::Direct as usize].set(&settings.direct);
        self.settings = settings;
        self.loaded = true;
    }
    fn wake(&self) -> Result<WakeSettings, &'static str> {
        let get = |field: Field| self.fields[field as usize].value.as_str();
        let mac = get(Field::Mac);
        if WakeSettings::new(mac, "", 9).is_err() {
            return Err("InvalidWakeMac");
        }
        let port = get(Field::Port)
            .parse()
            .map_err(|_| "InvalidWakeDestination")?;
        WakeSettings::new(mac, get(Field::Destination), port).map_err(|_| "InvalidWakeDestination")
    }
}

impl App {
    pub(super) fn current_device(&self) -> Option<&Peer> {
        let d = self.view.roster.current()?;
        self.peers
            .get(self.view.roster.selected)
            .filter(|p| p.fingerprint == d.fingerprint && (p.platform == "android") == d.android)
    }

    /// Only the visible Connect action saves the edited address. A fast
    /// arrow-key/Enter sequence may outrun the settings loader for the new row.
    pub fn device_before_connect(&mut self) -> bool {
        if self.view.page != Page::Connection
            || self.view.modal
            || self.view.device_modal()
            || self.view.phone_modal()
            || self.closing
            || self.installed_busy
            || self.isolated
            || self.view.status.connected
            || self.view.status.connecting
            || self.view.status.ending
        {
            return false;
        }
        if self.view.lan_only {
            let address = self.view.devices.lan_address();
            if address.parse::<std::net::Ipv4Addr>().is_err() {
                self.view.status.message = self.view.text("ChoosePcPeriod").to_owned();
                self.device_focus(edit(Field::Address));
                return false;
            }
            if self.view.devices.fields[Field::PairCode as usize]
                .value
                .len()
                != 6
            {
                self.view.status.message = self.view.text("CodeMustBeSixDigits").to_owned();
                self.device_focus(edit(Field::PairCode));
                return false;
            }
            if let Some(index) = self
                .peers
                .iter()
                .position(|p| p.online && p.host == address)
            {
                self.view.roster.select(index);
            }
            return true;
        }
        let Some(peer) = self.current_device() else {
            return false;
        };
        if !self.view.devices.pending_direct(peer) {
            return true;
        }
        self.device_action(action(DeviceAction::Save(Field::Direct)));
        let d = &self.view.devices;
        let saved = d.fields[Field::Direct as usize].value == d.settings.direct;
        if !saved {
            self.view.routing = true;
            self.device_focus(edit(Field::Direct));
        }
        saved
    }

    pub fn device_tick(&mut self) {
        if self.view.page != Page::Connection
            || self.view.modal
            || self.view.device_modal()
            || self.view.phone_modal()
            || self.minimized
            || self.local.hidden_since.is_some()
            || !self.view.status.can_choose_device()
            || !matches!(self.view.focus, None | Some(Action::Row(_)))
            || self
                .view
                .devices
                .search
                .until
                .is_some_and(|t| t <= Instant::now())
        {
            self.view.devices.search = TypeSelect::default();
        }
        let editing = (self.view.page == Page::Connection && !self.view.modal && !self.closing)
            .then(|| focus_field(self.view.focus))
            .flatten();
        for (index, field) in self.view.devices.fields.iter_mut().enumerate() {
            if editing.map(|f| f as usize) != Some(index) {
                field.undo = Undo::default();
            }
        }
        if self.view.devices.overlay.pending_removal() {
            return;
        }
        if self.view.page != Page::Connection || self.view.modal || self.closing {
            self.view.devices.overlay = Overlay::None;
            return;
        }
        let current = self.current_device();
        let id = current.map(|p| p.fingerprint.clone()).unwrap_or_default();
        if self.view.lan_only {
            if id != self.view.devices.fingerprint {
                let host = current.map(|p| p.host.clone()).unwrap_or_default();
                let d = &mut self.view.devices;
                d.fingerprint = id;
                d.fields[Field::Address as usize].set(&host);
                d.fields[Field::PairCode as usize].set("");
                self.dirty = true;
            }
            return;
        }
        let approved = !self.isolated
            && current.is_some_and(|p| self.controller.as_ref().is_some_and(|c| c.may_manage(p)));
        let suggested = current
            .map(|p| p.suggested_wake_mac.clone())
            .unwrap_or_default();
        let changed = id != self.view.devices.fingerprint;
        let d = &mut self.view.devices;
        if changed || d.approved != approved {
            let revision = d.revision.wrapping_add(1);
            let busy = d.wake_busy;
            *d = Devices {
                search: std::mem::take(&mut d.search),
                hints: std::mem::take(&mut d.hints),
                tips: std::mem::take(&mut d.tips),
                fingerprint: id,
                approved,
                revision,
                wake_busy: busy,
                reload_at: Some(Instant::now() + Duration::from_millis(150)),
                ..Default::default()
            };
            if changed {
                self.view.errors = false;
            }
            if matches!(self.view.focus, Some(Action::Device(_))) {
                self.view.focus = None;
            }
            self.dirty = true;
        }
        d.suggested_mac = suggested;
        if self.isolated
            || d.fingerprint.is_empty()
            || d.loading
            || d.reload_at.is_none_or(|t| t > Instant::now())
        {
            return;
        }
        let Some(client) = self.controller.clone() else {
            return;
        };
        let Some(peer) = self.peers.get(self.view.roster.selected).cloned() else {
            return;
        };
        let fingerprint = d.fingerprint.clone();
        let revision = d.revision;
        let root = self.view.root.clone();
        d.loading = true;
        d.reload_at = None;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let settings = client.device_options(&peer);
            let errors =
                rd_desktop_cli::recent_errors(&root, &fingerprint, &peer.host, &peer.support_id)
                    .unwrap_or_default();
            let _ = tx.send(Event::Device(DeviceResult::Loaded {
                fingerprint,
                revision,
                settings,
                errors,
            }));
        });
    }

    pub fn device_reply(&mut self, result: DeviceResult) {
        let d = &mut self.view.devices;
        match result {
            DeviceResult::SelectionFailed(revision, e) => {
                if self.local.selection_revision == revision {
                    self.view.status.message = e.to_string();
                }
            }
            DeviceResult::Loaded {
                fingerprint,
                revision,
                settings,
                errors,
            } => {
                if d.fingerprint != fingerprint || d.revision != revision {
                    return;
                }
                d.loading = false;
                d.errors = errors;
                match settings {
                    Ok(options) if !d.loaded => d.install(options),
                    Err(e) if d.approved => self.view.status.message = e.to_string(),
                    _ => (),
                }
            }
            DeviceResult::Wake {
                fingerprint,
                result,
            } => {
                d.wake_busy = false;
                if d.fingerprint == fingerprint {
                    self.view.status.message = self
                        .view
                        .text(match result {
                            Ok(()) => "WakePacketSent",
                            Err(e) if e.kind() == io::ErrorKind::NetworkUnreachable => {
                                "WakeNoNetwork"
                            }
                            Err(_) => "WakeSendFailed",
                        })
                        .into();
                }
            }
            DeviceResult::Confirmed {
                selected,
                revision,
                accepted,
            } => {
                if d.overlay != Overlay::ConfirmRemove || d.revision != revision {
                    return;
                }
                self.close_device_dialog();
                if !accepted
                    || !self.can_remove_device()
                    || !same_selection(&selected, self.current_device())
                {
                    return;
                }
                let Some(client) = self.controller.clone().filter(|c| c.may_manage(&selected))
                else {
                    self.view.status.message = self.view.text("ConnectionRemoveUnconfirmed").into();
                    return;
                };
                self.view.devices.overlay = Overlay::Removing;
                self.invalidate_discovery();
                let rows = self.peers.clone();
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let result = client.remove_confirmed(&selected, rows);
                    let _ = tx.send(Event::Device(DeviceResult::Removed(result)));
                });
            }
            DeviceResult::Removed(result) => {
                if d.overlay != Overlay::Removing {
                    return;
                }
                self.close_device_dialog();
                match result {
                    Ok(RosterChange { mut devices, cache }) => {
                        devices.sort_by_cached_key(|p| p.name.to_uppercase());
                        self.view
                            .roster
                            .replace(devices.iter().map(Device::from).collect(), None);
                        self.peers = devices;
                        self.view.apply_updates(Vec::new());
                        self.view.status.message =
                            cache.err().map(|e| e.to_string()).unwrap_or_default();
                        self.view.right_scroll = 0;
                        self.next_refresh = Instant::now();
                    }
                    Err(_) => {
                        self.view.status.message =
                            self.view.text("ConnectionRemoveUnconfirmed").into()
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn device_focus(&mut self, a: Action) {
        self.view.focus = Some(a);
        if let Some(k) = focus_field(Some(a)) {
            self.view.devices.fields[k as usize].select_all();
        }
    }

    fn close_device_dialog(&mut self) {
        self.view.devices.overlay = Overlay::None;
        self.view.devices.wake_error = None;
        self.view.focus = None;
        self.view.pointer = None;
        self.view.pressed = None;
        self.view.areas.clear();
        self.dirty = true;
    }

    fn can_remove_device(&self) -> bool {
        let v = &self.view;
        !self.isolated
            && !self.view_only
            && !self.closing
            && !self.installed_busy
            && self.local.hidden_since.is_none()
            && self.local.pending_discovery.is_empty()
            && v.page == Page::Connection
            && v.can_control
            && !v.modal
            && !v.phone_modal()
            && self.playback.is_none()
            && !v.status.connected
            && !v.status.connecting
            && !v.status.ending
            && !v.status.refreshing
            && !v.updates.active()
            && !v.devices.wake_busy
    }

    fn confirm_remove(&mut self, peer: Peer) {
        self.close_device_dialog();
        self.view.devices.overlay = Overlay::ConfirmRemove;
        let revision = self.view.devices.revision;
        let message = self
            .view
            .text("ConnectionRemoveEverywhere")
            .replace("{0}", &peer.name);
        let title = self.view.text("ConnectionRemoveTitle");
        let hwnd = self.hwnd as usize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let accepted = unsafe {
                MessageBoxW(
                    hwnd as HWND,
                    wide(&message).as_ptr(),
                    wide(title).as_ptr(),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                ) == IDYES
            };
            let _ = tx.send(Event::Device(DeviceResult::Confirmed {
                selected: Box::new(peer),
                revision,
                accepted,
            }));
        });
    }

    pub fn device_action(&mut self, a: Action) {
        use DeviceAction::*;
        if self.view.devices.overlay.pending_removal() {
            return;
        }
        self.dirty = true;
        if a == Action::Device(Cancel) {
            self.close_device_dialog();
            return;
        }
        if self.view.page != Page::Connection || self.view.modal {
            return;
        }
        if self.view.lan_only {
            if let Action::Device(Edit(k @ (Field::Address | Field::PairCode))) = a
                && self.view.status.can_choose_device()
            {
                self.device_focus(edit(k));
            }
            return;
        }
        if a == Action::Errors {
            self.view.errors = !self.view.errors;
            if self.view.errors {
                self.view.devices.reload_at = Some(Instant::now());
            }
            return;
        }
        if a == Action::Routing {
            self.view.routing = !self.view.routing;
            if self.view.routing && !self.view.devices.loaded {
                self.view.devices.reload_at = Some(Instant::now());
            }
            return;
        }
        let Some(peer) = self.current_device().cloned() else {
            return;
        };
        let Some(client) = self.controller.clone() else {
            return;
        };
        if self.isolated
            || self.closing
            || self.view.status.connecting
            || self.view.status.ending
            || self.view.devices.fingerprint != peer.fingerprint
            || !client.may_manage(&peer)
        {
            return;
        }
        let session = self.playback.is_some() || self.view.status.connected;
        let d = &self.view.devices;
        if d.wake_busy {
            return;
        }
        match a {
            Action::DeviceMenu if !session => {
                self.view.devices.overlay = Overlay::Menu;
                self.device_focus(action(if peer.platform == "windows" {
                    Maintenance
                } else {
                    Remove
                }));
            }
            Action::Device(Remove) if d.overlay == Overlay::Menu && self.can_remove_device() => {
                self.confirm_remove(peer);
            }
            Action::Device(Maintenance) if !session && d.overlay == Overlay::Menu => {
                self.close_device_dialog();
                self.open_maintenance();
            }
            Action::Device(Edit(k)) if d.loaded => self.device_focus(edit(k)),
            Action::Device(Save(field @ (Field::Nickname | Field::Direct))) if d.loaded => {
                if session && field == Field::Direct {
                    return;
                }
                let text = d.fields[field as usize].value.clone();
                let result = if field == Field::Nickname {
                    client.save_cursor_name(&peer, &text)
                } else {
                    client.save_direct_address(&peer, &text)
                };
                match result.and_then(|_| client.device_options(&peer)) {
                    Ok(new) => {
                        let v = &mut self.view.devices;
                        let word = if field == Field::Nickname {
                            if !v.pending_direct(&peer) {
                                v.fields[Field::Direct as usize].set(&new.direct);
                            }
                            v.fields[field as usize].set(&new.nickname);
                            "CursorNicknameSaved"
                        } else {
                            v.fields[field as usize].set(&new.direct);
                            "WanAddressSaved"
                        };
                        v.settings = new;
                        if field == Field::Direct {
                            self.invalidate_discovery();
                        }
                        self.view.status.message = self.view.text(word).into();
                    }
                    Err(e) => {
                        self.view.status.message = if e.kind() == io::ErrorKind::InvalidData {
                            self.view
                                .text(if field == Field::Nickname {
                                    "InvalidCursorNickname"
                                } else {
                                    "InvalidWanAddress"
                                })
                                .into()
                        } else {
                            e.to_string()
                        };
                        self.device_focus(edit(field));
                    }
                }
            }
            Action::WakeSettings if d.loaded && peer.platform == "windows" => {
                if d.settings
                    .wake
                    .as_ref()
                    .is_some_and(|s| !s.helper_fingerprint.is_empty())
                {
                    self.view.status.message = self.view.text("WakeHelperUnavailable").into();
                    return;
                }
                self.view.devices.set_wake();
                self.view.devices.overlay = Overlay::Wake;
                self.device_focus(edit(Field::Mac));
            }
            Action::Device(Step(delta)) if d.overlay == Overlay::Wake => {
                let port = &mut self.view.devices.fields[Field::Port as usize];
                let next =
                    (port.value.parse::<i32>().unwrap_or(9) + i32::from(delta)).clamp(1, 65535);
                port.set(&next.to_string());
                self.device_focus(edit(Field::Port));
            }
            Action::Device(SaveWake) if d.overlay == Overlay::Wake => match d.wake() {
                Ok(settings) => match client.save_wake_settings(&peer, &settings) {
                    Ok(()) => {
                        self.view.devices.settings.wake = Some(settings);
                        self.view.status.message = self.view.text("WakeSettingsSaved").into();
                        self.close_device_dialog();
                    }
                    Err(e) => self.view.status.message = e.to_string(),
                },
                Err(key) => self.view.devices.wake_error = Some(key),
            },
            Action::Wake if !session && peer.platform == "windows" => {
                let Some(settings) = d.settings.wake.clone() else {
                    return;
                };
                if !settings.helper_fingerprint.is_empty() {
                    self.view.status.message = self.view.text("WakeHelperUnavailable").into();
                    return;
                }
                self.view.devices.wake_busy = true;
                self.view.status.message = self.view.text("WakeSending").into();
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let result = client.send_saved_wake(&peer, &settings);
                    let _ = tx.send(Event::Device(DeviceResult::Wake {
                        fingerprint: peer.fingerprint,
                        result,
                    }));
                });
            }
            _ => (),
        }
    }
}

impl App {
    pub fn device_failure(&mut self, name: &'static str, error: &io::Error) {
        if self.isolated
            || self.closing
            || self.view.status.ending
            || !matches!(
                name,
                "synchronization_failed"
                    | "stream_failed"
                    | "stream_interrupted"
                    | "connection_lost"
            )
            || error.kind() == io::ErrorKind::Interrupted
        {
            return;
        }
        let Some(peer) = self.active_peer.as_ref() else {
            return;
        };
        let now = time::OffsetDateTime::now_utc();
        let Ok(at) = now.format(&time::format_description::well_known::Rfc3339) else {
            return;
        };
        let mut bytes = [0u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            return;
        }
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        let code = rd_controller::remote_error_code(error).or(match error.kind() {
            io::ErrorKind::TimedOut => Some("timeout"),
            io::ErrorKind::PermissionDenied => Some("access_denied"),
            _ => None,
        });
        let signed_out = self
            .playback
            .as_ref()
            .and_then(|p| p.picture.as_ref())
            .is_some_and(|p| p.signed_out);
        let context = serde_json::json!({"machine":peer.host,"role":"controller","version":VERSION,
            "peerFingerprint":peer.fingerprint,"route":self.view.status.route,"connected":self.view.status.connected,
            "signingIn":signed_out});
        let item = serde_json::json!({"at":at,"name":name,"context":context,"errorCode":code});
        let record = serde_json::json!({"id":id,"firstSeen":at,"lastSeen":at,"occurrences":1,"failure":item,"history":[item]});
        let d = &mut self.view.devices;
        if peer.fingerprint == d.fingerprint {
            d.revision = d.revision.wrapping_add(1);
            d.loading = false;
            d.errors.insert(0, record.clone());
            d.errors.truncate(2);
            self.view.errors = true;
        }
        let directory = self.view.root.join("support-reports");
        let file = format!(
            "{:04}{:02}{:02}-incident-{id}.json",
            now.year(),
            now.month() as u8,
            now.day()
        );
        std::thread::spawn(move || {
            use std::{fs, os::windows::fs::MetadataExt};
            if fs::create_dir_all(&directory).is_err()
                || !fs::symlink_metadata(&directory).is_ok_and(|m| {
                    m.is_dir()
                        && m.file_attributes()
                            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                            == 0
                })
            {
                return;
            }
            if let Ok(output) = fs::File::create_new(directory.join(file)) {
                let _ = serde_json::to_writer(output, &record);
            }
        });
    }

    pub fn device_key(&mut self, k: u16) -> bool {
        if self.view.page != Page::Connection || self.view.modal {
            return false;
        }
        use DeviceAction::*;
        let overlay = self.view.devices.overlay;
        if overlay.pending_removal() {
            return true;
        }
        let focus = self.view.focus;
        let active = focus_field(focus);
        if overlay == Overlay::None && active.is_none() {
            if matches!(
                k,
                VK_UP
                    | VK_DOWN
                    | VK_HOME
                    | VK_END
                    | VK_PRIOR
                    | VK_NEXT
                    | VK_TAB
                    | VK_ESCAPE
                    | VK_RETURN
            ) {
                self.view.devices.search = TypeSelect::default();
            }
            return false;
        }
        self.dirty = true;
        if k == VK_ESCAPE {
            if overlay != Overlay::None {
                self.close_device_dialog();
            } else if let Some(field) = active {
                let d = &mut self.view.devices;
                d.fields[field as usize].set(if self.view.lan_only {
                    ""
                } else if field == Field::Nickname {
                    &d.settings.nickname
                } else {
                    &d.settings.direct
                });
                self.view.focus = None;
            }
            return true;
        }
        let shift = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
        let ctrl = crate::diagnostics::text_ctrl();
        if overlay == Overlay::Menu {
            if matches!(k, VK_TAB | VK_UP | VK_DOWN | VK_HOME | VK_END) {
                let android = self.view.roster.current().is_some_and(|d| d.android);
                let remove =
                    android || k == VK_END || (k != VK_HOME && focus != Some(action(Remove)));
                self.device_focus(action(if remove { Remove } else { Maintenance }));
            } else if matches!(k, VK_RETURN | VK_SPACE)
                && let Some(a) = focus
            {
                self.device_action(a);
            }
            return true;
        }
        if k == VK_TAB {
            if overlay == Overlay::Wake {
                let stops = [
                    edit(Field::Mac),
                    edit(Field::Destination),
                    edit(Field::Port),
                    action(Cancel),
                    action(SaveWake),
                ];
                let i = stops
                    .iter()
                    .position(|&a| Some(a) == focus)
                    .unwrap_or_default();
                self.device_focus(
                    stops[(i + if shift { stops.len() - 1 } else { 1 }) % stops.len()],
                );
            } else {
                self.view.focus_step(shift);
                if let Some(field) = focus_field(self.view.focus) {
                    self.device_focus(edit(field));
                }
            }
            return true;
        }
        if k == VK_RETURN || (k == VK_SPACE && active.is_none()) {
            if overlay == Overlay::Wake {
                self.device_action(action(if focus == Some(action(Cancel)) {
                    Cancel
                } else {
                    SaveWake
                }));
            } else if self.view.lan_only && active.is_some() {
                self.action(Action::Connect);
            } else if let Some(field) = active {
                self.device_action(action(Save(field)));
            }
            return true;
        }
        let Some(field) = active else {
            return overlay != Overlay::None;
        };
        if field == Field::Port && matches!(k, VK_UP | VK_DOWN) {
            self.device_action(action(Step(if k == VK_UP { 1 } else { -1 })));
            return true;
        }
        let input = &mut self.view.devices.fields[field as usize];
        let (k, ctrl, shift) = edit_chord(k, ctrl, shift);
        if ctrl {
            match k {
                VK_A => input.select_all(),
                VK_V => {
                    if !self.isolated
                        && let Ok(text) = clipboard::read_text(self.hwnd)
                    {
                        input.insert(field, &text);
                    }
                }
                VK_C | VK_X if !self.isolated && !input.selection().is_empty() => {
                    let copied = clipboard::write_text(self.hwnd, &input.value[input.selection()]);
                    if copied.is_ok() && k == VK_X {
                        input.insert(field, "");
                    }
                }
                _ => input.move_to(k, ctrl, shift, field),
            }
        } else {
            input.move_to(k, ctrl, shift, field);
        }
        true
    }

    pub fn device_char(&mut self, k: u16) -> bool {
        if self.view.page != Page::Connection || self.view.modal {
            return false;
        }
        let Some(field) = focus_field(self.view.focus) else {
            if k >= 32
                && k != 127
                && self.view.status.can_choose_device()
                && !self.view.device_modal()
                && !self.view.phone_modal()
                && matches!(self.view.focus, None | Some(Action::Row(_)))
                && !crate::diagnostics::text_ctrl()
            {
                if self
                    .view
                    .devices
                    .search
                    .select(&mut self.view.roster, k, Instant::now())
                {
                    self.remember();
                    self.dirty = true;
                }
                return true;
            }
            return self.view.device_modal();
        };
        if k >= 32 && k != 127 {
            self.view.devices.fields[field as usize].input(field, k);
            self.view.devices.wake_error = None;
            self.dirty = true;
        }
        true
    }
}

fn route_key(value: &str) -> &'static str {
    match value {
        "Direct LAN" => "ConnectionDirectLan",
        "Direct WAN" => "ConnectionDirectWan",
        "Relay" => "ConnectionRelay",
        _ => "",
    }
}

fn error_text(view: &View, record: &Value) -> String {
    let failure = &record["failure"];
    let name = failure["name"].as_str().unwrap_or("");
    let code = failure["errorCode"].as_str().unwrap_or("");
    if name == "route_failed" {
        let route = route_key(failure["context"]["route"].as_str().unwrap_or(""));
        return view
            .text(if code == "timeout" {
                "ConnectionRouteTimeout"
            } else {
                "ConnectionRouteFailure"
            })
            .replace(
                "{0}",
                if route.is_empty() {
                    "—"
                } else {
                    view.text(route)
                },
            );
    }
    view.text(match code {
        "access_denied" => "ConnectionAccessDenied",
        "session_ended" => "ConnectionSessionEnded",
        "session_busy" => "DeviceInUse",
        _ if name == "synchronization_failed" && code == "timeout" => "ConnectionNoReply",
        _ if name == "synchronization_failed" => "ConnectionRetryHelp",
        _ if failure["context"]["signingIn"] == true => "ConnectionSignInInterrupted",
        _ if matches!(name, "stream_interrupted" | "stream_failed") => {
            "ConnectionScreenInterrupted"
        }
        _ => "ConnectionSessionInterrupted",
    })
    .to_owned()
}

pub(super) fn shade(c: &Canvas, w: i32, h: i32) {
    let mut graphics = std::ptr::null_mut();
    let mut brush = std::ptr::null_mut();
    // SAFETY: the owner canvas and its DC remain alive throughout this paint.
    unsafe {
        if GdipCreateFromHDC(c.dc, &mut graphics) == 0 {
            if GdipCreateSolidFill(0x52000000, &mut brush) == 0 {
                GdipFillRectangleI(graphics, brush.cast(), 0, 0, c.scale(w), c.scale(h));
                GdipDeleteBrush(brush.cast());
            }
            GdipDeleteGraphics(graphics);
        }
    }
}

impl View {
    pub fn device_modal(&self) -> bool {
        self.page == Page::Connection && !self.modal && self.devices.overlay != Overlay::None
    }

    pub fn draw_recent_errors(&mut self, c: &Canvas, x: i32, mut y: i32, width: i32) -> i32 {
        let p = c.colors;
        let current = self
            .roster
            .current()
            .is_some_and(|row| row.fingerprint == self.devices.fingerprint);
        if !current || self.devices.errors.is_empty() {
            let message = self.text("ConnectionNoRecentErrors");
            let height = c.measure(message, 16, false, width).1.max(23);
            c.text(
                Rect(x, y + 4, width, height),
                message,
                16,
                false,
                p.muted,
                WRAP,
            );
            return y + height + 20;
        }
        for (i, record) in self.devices.errors.iter().take(2).enumerate() {
            y += if i == 0 { 4 } else { 14 };
            let text = error_text(self, record);
            let age = self.history_time(record["lastSeen"].as_str().unwrap_or(""), true);
            let col = 90.min(width / 3);
            let height = c.measure(&text, 17, false, width - col - 6).1.max(22);
            c.text(
                Rect(x, y, width - col - 6, height),
                &text,
                17,
                false,
                p.text,
                WRAP,
            );
            c.text(
                Rect(x + width - col, y, col, 22),
                &age,
                15,
                false,
                p.muted,
                RIGHT,
            );
            y += height;
        }
        y + 16
    }

    pub(super) fn device_field(&mut self, c: &Canvas, b: Rect, k: Field, enabled: bool) {
        let p = c.colors;
        let active = enabled && self.focus == Some(edit(k));
        if enabled {
            self.areas.push((b, edit(k)));
        }
        let item = &self.devices.fields[k as usize];
        let px = if k == Field::PairCode {
            27
        } else if b.3 >= 50 {
            17
        } else {
            15
        };
        c.round(
            b,
            6.,
            if enabled { p.input } else { p.canvas },
            Some(if active { TEAL } else { p.border }),
        );
        let body = Rect(
            b.0 + 12,
            b.1 + 2,
            b.2 - 24 - if k == Field::Port { 26 } else { 0 },
            b.3 - 4,
        );
        let clip = c.clip(body);
        let caret = c.measure(&item.value[..item.caret], px, false, 0).0;
        let offset = if active {
            (caret - body.2 + 3).max(0)
        } else {
            0
        };
        let start = if k == Field::PairCode {
            body.0 + (body.2 - c.measure(&item.value, px, false, 0).0) / 2
        } else {
            body.0 - offset
        };
        if item.value.is_empty() && !active {
            let placeholder = if k == Field::Nickname {
                self.text("CursorNicknameDefault")
            } else {
                k.placeholder()
            };
            c.text(body, placeholder, px, false, p.muted, LEFT);
        } else {
            let width = c.measure(&item.value, px, false, 0).0 + 4;
            c.text(
                Rect(start, body.1, width, body.3),
                &item.value,
                px,
                false,
                if enabled { p.text } else { p.muted },
                LEFT,
            );
            if active {
                let selection = item.selection();
                if selection.is_empty() {
                    c.fill(
                        Rect(start + caret, body.1 + (body.3 - px - 4) / 2, 1, px + 4),
                        p.text,
                    );
                } else {
                    let left = c.measure(&item.value[..selection.start], px, false, 0).0;
                    let marked = &item.value[selection];
                    let span = c.measure(marked, px, false, 0).0;
                    let highlight =
                        Rect(start + left, body.1 + (body.3 - px - 4) / 2, span, px + 4);
                    c.fill(highlight, TEAL);
                    c.text(
                        Rect(start + left, body.1, span + 4, body.3),
                        marked,
                        px,
                        false,
                        WHITE,
                        LEFT,
                    );
                }
            }
        }
        c.unclip(clip);
        if k == Field::Port {
            for (dy, step, text) in [(1, 1, "▴"), (b.3 / 2, -1, "▾")] {
                let hit = Rect(b.0 + b.2 - 28, b.1 + dy, 26, b.3 / 2 - 1);
                c.text(hit, text, 16, false, p.text, CENTER);
                if enabled {
                    self.areas.push((hit, action(DeviceAction::Step(step))));
                }
            }
        }
    }

    pub fn draw_route_settings(&mut self, c: &Canvas, x: i32, mut y: i32, width: i32) -> i32 {
        let p = c.colors;
        let Some(selected) = self.roster.current() else {
            return y;
        };
        let android = selected.android;
        let same = selected.fingerprint == self.devices.fingerprint;
        let base = same
            && self.devices.approved
            && self.devices.loaded
            && !self.status.connecting
            && !self.status.ending
            && !self.devices.wake_busy;
        for (field, title, help) in [
            (Field::Nickname, "CursorNickname", "CursorNicknameHelp"),
            (Field::Direct, "OptionalWanAddress", "ConnectionWanHelp"),
        ] {
            let available = base && (field != Field::Direct || !self.status.connected);
            let label = self.text(title);
            let height = c.measure(label, 15, false, width).1.max(21);
            c.text(Rect(x, y, width, height), label, 15, false, p.text, WRAP);
            y += height + 4;
            let save_width = 98.min(width / 2);
            self.device_field(c, Rect(x, y, width - save_width - 8, 38), field, available);
            self.button(
                c,
                Rect(x + width - save_width, y, save_width, 38),
                action(DeviceAction::Save(field)),
                "SaveWanAddress",
                "",
                false,
                available,
            );
            y += 42;
            let value = self.text(help);
            let height = c.measure(value, 14, false, width).1.max(19);
            c.text(Rect(x, y, width, height), value, 14, false, p.muted, WRAP);
            y += height + 16;
        }
        if !android {
            c.text(
                Rect(x, y, width, 23),
                self.text("ConnectionWakeSection"),
                15,
                false,
                p.text,
                LEFT,
            );
            y += 27;
            let button = 192.min(width);
            let vertical = width < 2 * button + 8;
            let wake = base && self.devices.settings.wake.is_some() && !self.status.connected;
            self.button(
                c,
                Rect(x, y, button, 38),
                Action::Wake,
                "ConnectionWakeComputer",
                "Wake",
                false,
                wake,
            );
            let x2 = if vertical { x } else { x + button + 8 };
            if vertical {
                y += 43;
            }
            self.button(
                c,
                Rect(x2, y, button, 38),
                Action::WakeSettings,
                "WakeSettings",
                "Settings",
                false,
                base,
            );
            y += 48;
        }
        y
    }
}

impl View {
    pub fn device_cursor_name(&self, fingerprint: &str) -> Option<&str> {
        let d = &self.devices;
        (d.fingerprint == fingerprint && d.loaded && !d.settings.nickname.is_empty())
            .then_some(&d.settings.nickname)
    }

    pub fn draw_devices(&mut self, c: &Canvas, w: i32, h: i32) {
        if !self.device_modal() {
            return;
        }
        if self.devices.overlay.pending_removal() {
            self.areas.clear();
            return;
        }
        let Some(row) = self.roster.current() else {
            return;
        };
        if row.fingerprint != self.devices.fingerprint {
            return;
        }
        let name = row.name.clone();
        let android = row.android;
        let menu_anchor = self
            .areas
            .iter()
            .find(|(_, a)| *a == Action::DeviceMenu)
            .map(|p| p.0)
            .unwrap_or(Rect(w - 68, 129, 46, 36));
        self.areas.clear();
        let p = c.colors;
        if self.devices.overlay == Overlay::Menu {
            let maintain = format!("{}…", self.text("MaintTitle"));
            let remove = self.text("ConnectionRemoveComputer");
            let span = (c
                .measure(&maintain, 15, false, 0)
                .0
                .max(c.measure(remove, 15, false, 0).0)
                + 34)
                .max(174);
            let height = if android { 38 } else { 72 };
            let x = (menu_anchor.0 + menu_anchor.2 - span).max(0);
            let y = (menu_anchor.1 + menu_anchor.3).clamp(0, (h - height).max(0));
            self.areas
                .push((Rect(0, 0, w, h), action(DeviceAction::Cancel)));
            c.round(Rect(x, y, span, height), 4., p.surface, Some(p.border));
            for (item, label, top, color) in [
                (DeviceAction::Maintenance, maintain.as_str(), y + 2, p.text),
                (DeviceAction::Remove, remove, y + height - 36, p.danger),
            ] {
                if android && item == DeviceAction::Maintenance {
                    continue;
                }
                let b = Rect(x + 2, top, span - 4, 34);
                let a = action(item);
                let enabled = self.devices.approved
                    && !self.status.connected
                    && !self.status.connecting
                    && !self.status.ending
                    && (item != DeviceAction::Remove
                        || (!self.status.refreshing && !self.updates.active()))
                    && !self.devices.wake_busy;
                if enabled {
                    self.areas.push((b, a));
                    if self.pointer == Some(a) || self.focus == Some(a) {
                        c.fill(b, if p.dark { p.selected } else { 0xe3f6f8 });
                    }
                }
                c.text(
                    b.inset(12, 0),
                    label,
                    15,
                    false,
                    if enabled { color } else { p.muted },
                    LEFT,
                );
            }
            return;
        }
        shade(c, w, h);
        let width = (w - 32).clamp(300, 668);
        let height = (h - 32).clamp(350, 726);
        let x = (w - width) / 2;
        let y = (h - height) / 2;
        let inset = 34;
        let left = x + inset;
        let body = width - 2 * inset;
        let right = left + body;
        let small = height < 635;
        let header = if small { 89 } else { 118 };
        let footer = y + height - if small { 72 } else { 92 };
        let field_height = if small { 38 } else { 50 };
        let row_height = if small { 21 } else { 24 };
        let margin = if small { 12 } else { 32 };
        c.round(Rect(x, y, width, height), 8., p.surface, Some(p.border));
        c.glyph(
            Rect(left, y + if small { 23 } else { 36 }, 44, 44),
            "Wake",
            p.text,
        );
        c.text(
            Rect(x + 102, y + if small { 12 } else { 30 }, width - 182, 38),
            self.text("WakeSettings"),
            30,
            true,
            p.text,
            LEFT,
        );
        c.text(
            Rect(x + 102, y + if small { 49 } else { 72 }, width - 182, 26),
            &name,
            19,
            false,
            p.muted,
            LEFT,
        );
        let close = Rect(x + width - 60, y + 18, 40, 40);
        let cancel = action(DeviceAction::Cancel);
        self.areas.push((close, cancel));
        c.glyph(close.inset(10, 10), "Close", p.text);
        c.fill(Rect(left, y + header - 1, body, 1), p.border);
        let clip = c.clip(Rect(left, y + header, body, footer - y - header));
        let mut yy = y + header + margin;
        c.text(
            Rect(left, yy, body, row_height),
            self.text("WakeMac"),
            17,
            false,
            p.text,
            LEFT,
        );
        yy += row_height + 8;
        self.device_field(c, Rect(left, yy, body, field_height), Field::Mac, true);
        yy += field_height + if small { 13 } else { 38 };
        let division = body * 72 / 100;
        let (address, port) = (division - 20, body - division);
        let addr_label = self.text("WakeDestination");
        let label_height = c.measure(addr_label, 17, false, address).1.max(row_height);
        c.text(
            Rect(left, yy, address, label_height),
            addr_label,
            17,
            false,
            p.text,
            WRAP,
        );
        c.text(
            Rect(left + division, yy, port, label_height),
            self.text("WakePort"),
            17,
            false,
            p.text,
            LEFT,
        );
        yy += label_height + 8;
        self.device_field(
            c,
            Rect(left, yy, address, field_height),
            Field::Destination,
            true,
        );
        self.device_field(
            c,
            Rect(left + division, yy, port, field_height),
            Field::Port,
            true,
        );
        yy += field_height + 6;
        let note = self.text("WakeDestinationHelp");
        let note_height = c.measure(note, 15, false, body).1.max(20);
        c.text(
            Rect(left, yy, body, note_height),
            note,
            15,
            false,
            p.muted,
            WRAP,
        );
        yy += note_height + if small { 12 } else { 38 };
        let warning = self.text("WakePrerequisite");
        let lines = c.measure(warning, 17, false, body - 52).1.max(28);
        c.text(Rect(left, yy, 28, 28), "ⓘ", 25, false, p.muted, CENTER);
        c.text(
            Rect(left + 52, yy, body - 52, lines),
            warning,
            17,
            false,
            p.text,
            WRAP,
        );
        yy += lines + 10;
        if let Some(key) = self.devices.wake_error {
            let error = self.text(key);
            let line = c.measure(error, 15, false, body).1.max(21);
            let top = yy.min(footer - line - 3);
            c.fill(Rect(left, top, body, line + 3), p.surface);
            c.text(
                Rect(left, top, body, line),
                error,
                15,
                false,
                p.danger,
                WRAP,
            );
        }
        c.unclip(clip);
        c.fill(Rect(left, footer, body, 1), p.border);
        let y = footer + if small { 11 } else { 16 };
        let save_width = 148.max(
            c.measure(self.text("ConnectionSaveSettings"), 16, false, 0)
                .0
                + 26,
        );
        let cancel_width = 110.max(c.measure(self.text("Cancel"), 16, false, 0).0 + 26);
        let save_x = right - save_width;
        let cancel_x = save_x - 14 - cancel_width;
        let note = self.text("WakeAfterSaving");
        let w = (cancel_x - left - 12).min(300);
        let message = c.measure(note, 15, false, w).1;
        c.text(
            Rect(left, y + (48 - message) / 2, w, message),
            note,
            15,
            false,
            p.muted,
            WRAP,
        );
        self.button(
            c,
            Rect(cancel_x, y, cancel_width, 48),
            cancel,
            "Cancel",
            "",
            false,
            true,
        );
        self.button(
            c,
            Rect(save_x, y, save_width, 48),
            action(DeviceAction::SaveWake),
            "ConnectionSaveSettings",
            "",
            true,
            self.devices.approved,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_hints_follow_rows_on_a_never_shown_fixture() {
        use std::ptr::{null, null_mut};
        use windows_sys::{
            Win32::UI::{Controls::TTM_GETTOOLCOUNT, WindowsAndMessaging::*},
            core::w,
        };
        // A bare, hidden Win32 owner. No app, profile, cursor or input.
        unsafe {
            let owner = CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                320,
                180,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!owner.is_null());
            let mut list = Devices::default();
            let row = (Rect(0, 0, 320, 49), wide("Demo · offline"));
            list.hints = vec![row.clone(), (Rect(0, 49, 320, 49), wide("Other · offline"))];
            list.set_tips(owner, 96);
            let count = SendMessageW(list.tips.window, TTM_GETTOOLCOUNT, 0, 0);
            list.hints = vec![row];
            list.set_tips(owner, 144);
            let resized = SendMessageW(list.tips.window, TTM_GETTOOLCOUNT, 0, 0);
            let tips = list.tips.window;
            DestroyWindow(owner);
            assert_eq!((count, resized), (2, 1));
            assert_eq!(IsWindow(tips), 0);
        }
    }
    #[test]
    fn hints_keep_the_reported_name_localized_state_and_complete_version() {
        let v = crate::accessibility::tests::test_view();
        let mut p = Peer {
            name: "Test (Android)".into(),
            platform: "android".into(),
            online: true,
            state: "phone".into(),
            ..Default::default()
        };
        let phone = Device::from(&p);
        assert_eq!(phone.name, "Test");
        assert_eq!(
            v.device_hint(&phone),
            format!("Test (Android) · {}", v.text("Available"))
        );
        p.name = "PC".into();
        p.platform = "windows".into();
        p.state = "current".into();
        p.version = "0.12.7.0".into();
        assert_eq!(
            v.device_hint(&Device::from(&p)),
            format!("PC · {} · 0.12.7.0", v.text("ClientUpToDate"))
        );
    }
    #[test]
    fn list_search_cycles_wraps_and_keeps_a_prefix_across_refresh() {
        let mut r = Roster {
            visible: 1,
            ..Default::default()
        };
        let rows: Vec<_> = ["Alpha", "Alto", "Écran", "📱"]
            .map(|name| Device {
                name: name.into(),
                fingerprint: name.into(),
                ..Default::default()
            })
            .into();
        let mut s = TypeSelect::default();
        let now = Instant::now();
        r.replace(rows.clone(), Some("Alpha"));
        assert!(s.select(&mut r, b'a' as u16, now));
        assert_eq!(r.current().unwrap().name, "Alto");
        assert_eq!(r.first, 1);
        assert!(s.select(&mut r, b'A' as u16, now));
        assert_eq!(r.current().unwrap().name, "Alpha");
        r.replace(rows.into_iter().rev().collect(), None);
        for ch in "lt".encode_utf16() {
            assert!(s.select(&mut r, ch, now));
        }
        assert_eq!(r.current().unwrap().name, "Alto");
        let later = now + Duration::from_secs(2);
        assert!(s.select(&mut r, 'é' as u16, later));
        assert_eq!(r.current().unwrap().name, "Écran");
        for ch in "📱".encode_utf16() {
            s.select(&mut r, ch, later + Duration::from_secs(2));
        }
        assert_eq!(r.current().unwrap().name, "📱");
    }
    #[test]
    fn closing_drains_only_the_latest_pending_selection_after_an_in_flight_save() {
        let mut writer = SelectionWriter::default();
        let (tx, rx) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let started = tx.clone();
        writer
            .queue(move || {
                started.send(0).unwrap();
                wait.recv_timeout(Duration::from_secs(3)).unwrap();
            })
            .unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
        for id in 1..=100 {
            let done = tx.clone();
            writer.queue(move || done.send(id).unwrap()).unwrap();
        }
        release.send(()).unwrap();
        drop(writer);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![100]);
    }
    #[test]
    fn connect_never_saves_the_previous_rows_address_after_fast_navigation() {
        let mut d = Devices {
            fingerprint: "A".repeat(64),
            loaded: true,
            ..Default::default()
        };
        d.fields[Field::Direct as usize].set("example.test:45832");
        let earlier = Peer {
            fingerprint: d.fingerprint.clone(),
            ..Peer::default()
        };
        let newer = Peer {
            fingerprint: "B".repeat(64),
            ..Peer::default()
        };
        assert!(d.pending_direct(&earlier));
        assert!(!d.pending_direct(&newer));
        d.settings.direct = "example.test:45832".into();
        assert!(!d.pending_direct(&earlier));
    }

    #[test]
    fn unpair_warning_cannot_follow_a_changed_selection() {
        let selected = Peer {
            fingerprint: "A".repeat(64),
            name: "Desktop".into(),
            platform: "windows".into(),
            ..Default::default()
        };
        assert!(same_selection(&selected, Some(&selected)));
        assert!(!same_selection(&selected, None));
        for changed in [
            Peer {
                fingerprint: "B".repeat(64),
                ..selected.clone()
            },
            Peer {
                name: "Renamed".into(),
                ..selected.clone()
            },
            Peer {
                platform: "android".into(),
                ..selected.clone()
            },
        ] {
            assert!(!same_selection(&selected, Some(&changed)));
        }
    }

    #[test]
    fn lan_code_accepts_six_digits_once_and_clears_the_editor() {
        let mut fields = Devices::default();
        let editor = &mut fields.fields[Field::PairCode as usize];
        editor.insert(Field::PairCode, "01a2 3456");
        assert_eq!(fields.take_lan_code(), "012345");
        assert!(fields.take_lan_code().is_empty());
    }

    #[test]
    fn inline_edits_observe_utf16_boundaries_and_field_limits() {
        let mut e = Edit::default();
        e.set("Zoë");
        e.input(Field::Nickname, 0xd83d);
        e.input(Field::Nickname, 0xde42);
        assert_eq!(e.value, "Zoë🙂");
        e.move_to(VK_BACK, false, false, Field::Nickname);
        assert_eq!(e.value, "Zoë");
        e.select_all();
        e.insert(Field::Port, "4a5832!");
        assert_eq!(e.value, "45832");
        e.select_all();
        e.insert(Field::Nickname, &"🙂".repeat(22));
        assert_eq!(e.value.encode_utf16().count(), 28);
    }

    #[test]
    fn word_edits_undo_and_reset_with_the_device_field() {
        let mut field = Edit::default();
        field.set("Zoë 🙂 Two");
        field.move_to(VK_LEFT, true, true, Field::Nickname);
        assert_eq!(&field.value[field.selection()], "Two");
        field.insert(Field::Nickname, "One");
        field.move_to(VK_Z, true, false, Field::Nickname);
        assert_eq!(field.value, "Zoë 🙂 Two");
        field.set("Next");
        field.move_to(VK_Z, true, false, Field::Nickname);
        assert_eq!(field.value, "Next");
    }
}
