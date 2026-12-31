//! Read-only MSAA for the owner-drawn workspace. HWND messages and painting
//! stay on the UI thread. COM clients see a detached tree containing only
//! control labels and public display state. There is intentionally no path
//! from an accessibility query to the viewer, input queue, or action handler.
use crate::{
    draw::Rect,
    model::{Action, Page, View},
};
use std::{
    cell::RefCell,
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{Arc, RwLock},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::{ClientToScreen, ScreenToClient},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            Variant::{VARIANT, VT_I4},
        },
        UI::{
            Accessibility::*,
            Controls::{
                STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_OFFSCREEN,
                STATE_SYSTEM_PRESSED, STATE_SYSTEM_UNAVAILABLE,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{BSTR, GUID, HRESULT},
};

pub struct Apartment(bool);
pub fn start() -> Apartment {
    Apartment(unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) } >= 0)
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

#[derive(Default, Debug, PartialEq)]
struct Node {
    name: String,
    value: String,
    description: String,
    shortcut: &'static str,
    role: u32,
    state: u32,
    bounds: Rect,
    action: Option<Action>,
}
impl Node {
    fn new(name: &str, role: u32, bounds: Rect) -> Self {
        Self {
            name: name.to_string(),
            role,
            bounds,
            ..Default::default()
        }
    }
    fn selectable(&mut self, selected: bool) {
        self.state |= STATE_SYSTEM_SELECTABLE;
        if selected {
            self.state |= STATE_SYSTEM_SELECTED
        }
    }
    fn checked(&mut self, checked: bool) {
        self.role = ROLE_SYSTEM_CHECKBUTTON;
        if checked {
            self.state |= STATE_SYSTEM_CHECKED
        }
    }
    fn expanded(&mut self, expanded: bool) {
        self.state |= if expanded {
            STATE_SYSTEM_EXPANDED
        } else {
            STATE_SYSTEM_COLLAPSED
        };
    }
}

#[derive(Default)]
struct Tree {
    nodes: Vec<Node>,
    dpi: u32,
    focused: bool,
    focus: usize,
    selection: usize,
}
impl Tree {
    fn initial() -> Self {
        Self {
            nodes: vec![Node::new(
                "Remote Debugger",
                ROLE_SYSTEM_CLIENT,
                Rect::default(),
            )],
            dpi: 96,
            ..Default::default()
        }
    }
    fn child(&self, index: i32) -> Result<&Node, HRESULT> {
        self.nodes.get(index as usize).ok_or(E_INVALIDARG)
    }
    fn state(&self, index: i32) -> Result<u32, HRESULT> {
        let mut state = self.child(index)?.state;
        if self.focused && self.focus == index as usize {
            state |= STATE_SYSTEM_FOCUSED
        }
        Ok(state)
    }
    fn hit(&self, pos: POINT) -> Option<usize> {
        self.nodes.iter().rposition(|node| {
            let b = node.bounds.scaled(self.dpi);
            node.state & (STATE_SYSTEM_OFFSCREEN | STATE_SYSTEM_INVISIBLE) == 0
                && pos.x >= b.left
                && pos.x < b.right
                && pos.y >= b.top
                && pos.y < b.bottom
        })
    }
    fn navigate(&self, from: i32, direction: u32) -> Result<Option<i32>, HRESULT> {
        self.child(from)?;
        let last = self.nodes.len() as i32 - 1;
        let target = match direction {
            NAVDIR_FIRSTCHILD if from == 0 => 1,
            NAVDIR_LASTCHILD if from == 0 => last,
            NAVDIR_FIRSTCHILD | NAVDIR_LASTCHILD => return Ok(None),
            NAVDIR_NEXT | NAVDIR_DOWN | NAVDIR_RIGHT if from > 0 => from.saturating_add(1),
            NAVDIR_PREVIOUS | NAVDIR_UP | NAVDIR_LEFT if from > 0 => from - 1,
            NAVDIR_NEXT | NAVDIR_DOWN | NAVDIR_RIGHT | NAVDIR_PREVIOUS | NAVDIR_UP
            | NAVDIR_LEFT => return Ok(None),
            _ => return Err(E_INVALIDARG),
        };
        Ok((1..=last).contains(&target).then_some(target))
    }
    fn changes(&self, old: &Self) -> Vec<(u32, i32)> {
        let reordered = self.nodes.len() != old.nodes.len()
            || self
                .nodes
                .iter()
                .zip(&old.nodes)
                .any(|(a, b)| a.action != b.action || a.role != b.role);
        let mut result = Vec::new();
        if reordered {
            result.push((EVENT_OBJECT_REORDER, 0))
        }
        for (i, (a, b)) in self.nodes.iter().zip(&old.nodes).enumerate() {
            if reordered && i != 0 {
                break;
            }
            if a.name != b.name {
                result.push((EVENT_OBJECT_NAMECHANGE, i as i32));
            }
            if a.value != b.value {
                result.push((EVENT_OBJECT_VALUECHANGE, i as i32));
            }
            if a.state != b.state {
                result.push((EVENT_OBJECT_STATECHANGE, i as i32));
            }
            if a.bounds != b.bounds || self.dpi != old.dpi {
                result.push((EVENT_OBJECT_LOCATIONCHANGE, i as i32));
            }
        }
        if self.selection != 0
            && (reordered
                || self.selection != old.selection
                || self.nodes.get(self.selection).map(|a| &a.name)
                    != old.nodes.get(old.selection).map(|a| &a.name))
        {
            result.push((EVENT_OBJECT_SELECTION, self.selection as i32));
        }
        if self.focused
            && (!old.focused
                || reordered
                || self.focus != old.focus
                || self.nodes.get(self.focus).map(|a| a.action)
                    != old.nodes.get(old.focus).map(|a| a.action))
        {
            result.push((EVENT_OBJECT_FOCUS, self.focus as i32));
        }
        result
    }
}

// One GUI thread per workspace window. Neither the HWND nor a mutable View is
// used as a lifetime anchor. External readers may outlive the native window.
thread_local! {
    static CURRENT:RefCell<Option<Arc<Accessible>>>=const{RefCell::new(None)};
    static DISABLED:RefCell<Vec<(Rect,Action)>>=const{RefCell::new(Vec::new())};
}
pub fn disabled(b: Rect, a: Action) {
    DISABLED.with(|v| v.borrow_mut().push((b, a)));
}
pub fn disabled_checkpoint() -> impl FnOnce() {
    let start = DISABLED.with(|v| v.borrow().len());
    move || DISABLED.with(|v| v.borrow_mut().truncate(start))
}
fn current(hwnd: HWND) -> Option<Arc<Accessible>> {
    CURRENT.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|x| x.hwnd == hwnd as isize)
            .cloned()
    })
}
fn ensure(hwnd: HWND) -> Arc<Accessible> {
    if let Some(value) = current(hwnd) {
        return value;
    }
    let mut tree = Tree::initial();
    tree.focused = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() == hwnd };
    let value = Arc::new(Accessible {
        vtable: &TABLE,
        hwnd: hwnd as isize,
        tree: RwLock::new(Some(tree)),
    });
    CURRENT.with(|slot| slot.replace(Some(value.clone())));
    value
}
pub fn destroy(hwnd: HWND) {
    if let Some(value) = current(hwnd) {
        CURRENT.with(|slot| {
            slot.take();
        });
        *value.tree.write().unwrap_or_else(|e| e.into_inner()) = None;
        DISABLED.with(|v| v.borrow_mut().clear());
    }
}
pub fn focus(hwnd: HWND, focused: bool) {
    let Some(value) = current(hwnd) else { return };
    let id = {
        let mut lock = value.tree.write().unwrap_or_else(|e| e.into_inner());
        let Some(tree) = lock.as_mut() else { return };
        if tree.focused == focused {
            return;
        }
        tree.focused = focused;
        tree.focus as i32
    };
    notify(
        hwnd,
        if focused {
            EVENT_OBJECT_FOCUS
        } else {
            EVENT_OBJECT_STATECHANGE
        },
        id,
    );
}
fn notify(hwnd: HWND, event: u32, id: i32) {
    // NotifyWinEvent can reenter WM_GETOBJECT. Never call it with a borrow or
    // a snapshot lock outstanding.
    unsafe { NotifyWinEvent(event, hwnd, OBJID_CLIENT, id) }
}
pub fn update(hwnd: HWND, dpi: u32, view: &View) {
    let value = ensure(hwnd);
    let mut area = RECT::default();
    unsafe { GetClientRect(hwnd, &mut area) };
    let unit = |n: i32| ((i64::from(n) * 96 + i64::from(dpi) - 1) / i64::from(dpi.max(1))) as i32;
    let bounds = Rect(0, 0, unit(area.right), unit(area.bottom));
    let mut next = DISABLED.with(|v| {
        let mut omitted = v.borrow_mut();
        let tree = Tree::from_view(view, bounds, dpi, &omitted);
        omitted.clear();
        tree
    });
    let changes = {
        let mut guard = value.tree.write().unwrap_or_else(|e| e.into_inner());
        let Some(previous) = guard.as_mut() else {
            return;
        };
        next.focused = previous.focused;
        let events = next.changes(previous);
        *previous = next;
        events
    };
    for (event, id) in changes {
        notify(hwnd, event, id)
    }
}
pub fn object(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if lp as i32 != OBJID_CLIENT {
        return None;
    }
    let provider = Arc::into_raw(ensure(hwnd));
    // LresultFromObject obtains its own COM reference for marshalling.
    let result = unsafe { LresultFromObject(&IID_ACCESSIBLE, wp, provider.cast_mut().cast()) };
    unsafe { drop(Arc::from_raw(provider)) }
    Some(result)
}

fn tab(page: Page) -> &'static str {
    match page {
        Page::Give => "GiveControl",
        Page::Connection => "Connection",
        Page::Screen => "RemoteScreen",
        Page::Files => "Files",
        Page::Diagnostics => "Diagnostics",
        Page::Processes => "Processes",
    }
}
fn preference(view: &View, field: Action, i: usize) -> &'static str {
    crate::settings::option_name(view.language, field, i)
}
fn field_name(field: crate::devices::Field) -> &'static str {
    use crate::devices::Field::*;
    match field {
        Nickname => "CursorNickname",
        Direct => "OptionalWanAddress",
        Mac => "WakeMac",
        Destination => "WakeDestination",
        Port => "WakePort",
        Address => "LanIpv4Address",
        PairCode => "SixDigitCode",
    }
}

fn describe(view: &View, a: Action, b: Rect, enabled: bool) -> Option<Node> {
    use crate::{
        chat::PanelAction as C, devices::DeviceAction as D, diagnostics::ToolAction as T,
        file_browser::FileAction as F, phone::PhoneAction as P,
    };
    let mut node = Node::new("", ROLE_SYSTEM_PUSHBUTTON, b);
    node.action = Some(a);
    node.state = if enabled {
        STATE_SYSTEM_FOCUSABLE
    } else {
        STATE_SYSTEM_UNAVAILABLE
    };
    if enabled && view.pressed == Some(a) {
        node.state |= STATE_SYSTEM_PRESSED
    }
    let key = match a {
        Action::Page(page) => {
            node.role = ROLE_SYSTEM_PAGETAB;
            node.selectable(page == view.page);
            tab(page)
        }
        Action::Take => {
            node.role = ROLE_SYSTEM_PAGETAB;
            node.selectable(view.page != Page::Give);
            "TakeControl"
        }
        Action::Advanced => {
            node.expanded(view.advanced);
            "AdvancedTools"
        }
        Action::Power(true) => "RestartPcAction",
        Action::Power(false) => "ShutdownPcAction",
        Action::Settings => "Settings",
        Action::Row(i) => {
            let item = view.roster.devices.get(i)?;
            node.role = ROLE_SYSTEM_LISTITEM;
            node.selectable(view.roster.selected == i);
            node.name = item.name.clone();
            let status = if view.is_connected_device(item) {
                if view.status.reconnecting {
                    "Reconnecting"
                } else {
                    "Connected"
                }
            } else if item.state.is_empty() {
                if item.online {
                    "ConnectionOnline"
                } else {
                    "ConnectionOffline"
                }
            } else {
                item.state
            };
            let busy = view.updating(item);
            node.value = view
                .update_announcement(item)
                .unwrap_or_else(|| view.text(status).to_owned());
            if busy {
                node.state |= STATE_SYSTEM_BUSY
            }
            if !item.version.is_empty() {
                node.value.push_str(", ");
                node.value.push_str(
                    &item
                        .version
                        .split('.')
                        .take(3)
                        .collect::<Vec<_>>()
                        .join("."),
                );
            }
            node.description = format!("{} / {}", i + 1, view.roster.devices.len());
            if !item.fleet_state.is_empty() {
                node.description.push_str(". ");
                node.description.push_str(&view.device_hint(item));
            }
            if !busy && !view.status.connected && !view.status.connecting {
                node.shortcut = "Enter"
            }
            ""
        }
        Action::Refresh => {
            node.shortcut = "F5";
            if view.status.refreshing {
                node.state |= STATE_SYSTEM_BUSY
            }
            "Refresh"
        }
        Action::AddPhone => "PhoneAdd",
        Action::UpdateAll => "ConnectionUpdateAll",
        Action::Connect => {
            if view.status.connecting {
                node.state |= STATE_SYSTEM_BUSY
            }
            view.connect_caption()
        }
        Action::EndReceiving(_) => "EndSupport",
        Action::End => {
            if view.status.ending {
                node.state |= STATE_SYSTEM_BUSY
            };
            "EndSupport"
        }
        Action::DeviceMenu => {
            node.role = ROLE_SYSTEM_BUTTONMENU;
            "ConnectionDeviceActions"
        }
        Action::Errors => {
            node.expanded(view.errors);
            "ConnectionRecentErrors"
        }
        Action::Routing => {
            node.expanded(view.routing);
            "ConnectionSettings"
        }
        Action::Wake => "ConnectionWakeComputer",
        Action::WakeSettings => "WakeSettings",
        Action::Support => {
            node.checked(view.presence.support_enabled);
            node.description = view.text("GiveMaintenanceHelp").into();
            "AdminMaintenance"
        }
        Action::Sharing => {
            node.checked(view.presence.sharing);
            node.description = view.text("WindowsSharingHelp").into();
            "WindowsSharing"
        }
        Action::CloseSettings => {
            node.shortcut = "Esc";
            "Close"
        }
        Action::Theme | Action::Language => {
            node.role = ROLE_SYSTEM_COMBOBOX;
            node.expanded(view.dropdown == Some(a));
            let (index, key) = if a == Action::Theme {
                (view.prefs.theme as usize, "Theme")
            } else {
                (view.prefs.language as usize, "Language")
            };
            node.value = preference(view, a, index).into();
            key
        }
        Action::SetChoice(i) => {
            let field = view.dropdown?;
            node.role = ROLE_SYSTEM_LISTITEM;
            node.selectable(if field == Action::Theme {
                i == view.prefs.theme as usize
            } else {
                i == view.prefs.language as usize
            });
            node.name = preference(view, field, i).into();
            ""
        }
        Action::Monitor => {
            node.role = ROLE_SYSTEM_COMBOBOX;
            node.expanded(view.dropdown == Some(a));
            let current = view
                .viewer
                .monitors
                .iter()
                .position(|&(id, _)| id == view.viewer.monitor)
                .unwrap_or_default();
            node.value = view.monitor_label(current);
            "Monitor"
        }
        Action::MonitorAt(i) => {
            node.role = ROLE_SYSTEM_LISTITEM;
            node.selectable(
                view.viewer
                    .monitors
                    .get(i)
                    .map_or(i == 0, |&(id, _)| id == view.viewer.monitor),
            );
            node.name = view.monitor_label(i);
            ""
        }
        Action::Input => {
            node.checked(view.viewer.input_allowed && view.viewer.prefs.control);
            "MouseKeyboardControl"
        }
        Action::Clipboard => {
            node.checked(view.viewer.prefs.clipboard);
            "ShareClipboard"
        }
        Action::Economy => {
            node.checked(view.economy_enabled() && view.viewer.prefs.relay_economy);
            "RelayEconomy"
        }
        Action::Chat => {
            node.expanded(view.chat.open);
            "ChatGPT"
        }
        Action::Attention => {
            if view.viewer.phone {
                "Phone controls"
            } else {
                "Ctrl+Alt+Del"
            }
        }
        Action::FullScreen => {
            node.shortcut = "Ctrl+Alt+F12";
            if view.full {
                "ExitFullScreen"
            } else {
                "FullScreen"
            }
        }
        Action::Retry => "ConnectionRetryStream",
        Action::Phone(p) => match p {
            P::Close => "Close",
            P::Code => {
                node.role = ROLE_SYSTEM_TEXT;
                node.state |= STATE_SYSTEM_PROTECTED;
                "SixDigitCode"
            }
            P::Claim => "Continue",
            P::Renew => "PhoneRefreshQr",
            P::Share => "PhoneShareInstaller",
            P::Back => "PhoneBack",
            P::Copy => "PhoneCopyLink",
            P::Controller => {
                node.checked(view.phone.controller_checked());
                "PhoneAllowControl"
            }
            P::Cancel => "Cancel",
            P::Confirm => "PhoneConfirm",
        },
        Action::Device(d) => match d {
            D::Edit(field) => {
                node.role = ROLE_SYSTEM_TEXT;
                if field == crate::devices::Field::PairCode {
                    node.state |= STATE_SYSTEM_PROTECTED;
                }
                field_name(field)
            }
            D::Save(field) => {
                node.description = view.text(field_name(field)).into();
                "SaveWanAddress"
            }
            D::Step(n) => {
                if n > 0 {
                    "+"
                } else {
                    "−"
                }
            }
            D::SaveWake => "ConnectionSaveSettings",
            D::Maintenance => {
                node.role = ROLE_SYSTEM_MENUITEM;
                "MaintTitle"
            }
            D::Remove => {
                node.role = ROLE_SYSTEM_MENUITEM;
                "ConnectionRemoveComputer"
            }
            D::Cancel => "Cancel",
        },
        Action::File(f) => match f {
            F::Path => {
                node.role = ROLE_SYSTEM_TEXT;
                "RemoteFolder"
            }
            F::Selected => {
                node.role = ROLE_SYSTEM_TEXT;
                node.state |= STATE_SYSTEM_READONLY;
                "SelectedFile"
            }
            F::Row(i) => {
                node.role = ROLE_SYSTEM_ROW;
                node.selectable(view.files.row_selected(i));
                node.state |= STATE_SYSTEM_MULTISELECTABLE;
                node.name = format!("{} {}", view.text("File"), i + 1);
                ""
            }
            F::Column(i) => {
                node.role = ROLE_SYSTEM_COLUMNHEADER;
                *["Name", "FileType", "Size", "Modified"].get(i)?
            }
            F::Go => "OpenRemoteFolder",
            F::Parent => "ParentFolder",
            F::Refresh => "Refresh",
            F::Upload => "UploadFile",
            F::Folder => "UploadFolder",
            F::Download => "Download",
            F::Cancel => "Cancel",
        },
        Action::Diagnostic(d) => match d {
            T::Refresh => {
                node.shortcut = "F5";
                "Refresh"
            }
            T::Execute => "Execute",
            T::Cancel => "Cancel",
            T::Pid => {
                node.role = ROLE_SYSTEM_SPINBUTTON;
                node.value = view.diagnostics.displayed_pid().into();
                "PID"
            }
            T::Select(pid) => {
                node.role = ROLE_SYSTEM_ROW;
                node.selectable(view.diagnostics.selected_process() == Some(pid));
                (node.name, node.description) = view
                    .diagnostics
                    .visible_process(pid, view.language)
                    .unwrap_or_else(|| (format!("PID {pid}"), String::new()));
                ""
            }
            T::Sort(i) => {
                node.role = ROLE_SYSTEM_COLUMNHEADER;
                *[
                    "PID",
                    "Application",
                    "CPU %",
                    "RamMib",
                    "Responding",
                    "Window",
                ]
                .get(i)?
            }
            T::Operations => {
                let (index, open) = view.diagnostics.operation();
                node.role = ROLE_SYSTEM_COMBOBOX;
                node.expanded(open);
                node.value = crate::diagnostics::OPERATIONS.get(index)?.to_string();
                "Action"
            }
            T::Arguments => {
                node.role = ROLE_SYSTEM_TEXT;
                "JsonArguments"
            }
            T::Result => {
                node.role = ROLE_SYSTEM_TEXT;
                node.state |= STATE_SYSTEM_READONLY;
                "Result"
            }
            T::Choose(i) => {
                node.role = ROLE_SYSTEM_LISTITEM;
                node.selectable(view.diagnostics.operation().0 == i);
                node.name = crate::diagnostics::OPERATIONS.get(i)?.to_string();
                ""
            }
            T::Step(n) => {
                if n > 0 {
                    "+"
                } else {
                    "−"
                }
            }
            T::Side(n) => {
                if n > 0 {
                    "→"
                } else {
                    "←"
                }
            }
            T::Page(n) => {
                if n > 0 {
                    "↓"
                } else {
                    "↑"
                }
            }
        },
        Action::ChatPanel(p) => {
            match p {
                C::Settings => {
                    node.role = ROLE_SYSTEM_BUTTONMENU;
                    node.expanded(view.chat.menu_open());
                }
                C::Prompt => {
                    node.role = ROLE_SYSTEM_TEXT;
                    node.shortcut = "Enter";
                }
                C::Connect | C::Send | C::Approve(_) => {}
                C::Mode(mode) => {
                    node.role = ROLE_SYSTEM_MENUITEM;
                    if view.chat.selected_mode(mode) {
                        node.state |= STATE_SYSTEM_CHECKED
                    }
                }
                C::Another | C::Usage | C::SignOut => node.role = ROLE_SYSTEM_MENUITEM,
                C::Account(i) => {
                    node.role = ROLE_SYSTEM_MENUITEM;
                    if view.chat.selected_account(i) {
                        node.state |= STATE_SYSTEM_CHECKED
                    }
                    node.description = (i + 1).to_string();
                }
                C::Transcript => {
                    node.role = ROLE_SYSTEM_DOCUMENT;
                    node.state = (node.state & !STATE_SYSTEM_FOCUSABLE) | STATE_SYSTEM_READONLY;
                    if view.chat.busy() {
                        node.state |= STATE_SYSTEM_BUSY
                    }
                }
            }
            view.chat.button_label(p)
        }
    };
    if !key.is_empty() {
        node.name = view.text(key).into();
    }
    Some(node)
}
impl Tree {
    fn from_view(view: &View, bounds: Rect, dpi: u32, disabled: &[(Rect, Action)]) -> Self {
        let has = |test: fn(Action) -> bool| view.areas.iter().any(|&(_, a)| test(a));
        let phone = has(|a| matches!(a, Action::Phone(_)));
        let overlay =
            view.modal || phone || (!view.full && !has(|a| a == Action::Page(Page::Give)));
        let title = if view.modal {
            "Settings"
        } else if phone {
            "PhoneAdd"
        } else {
            tab(view.page)
        };
        let mut tree = Self {
            dpi,
            ..Self::initial()
        };
        let root = &mut tree.nodes[0];
        root.name = format!("Remote Debugger — {}", view.text(title));
        root.bounds = bounds;
        root.state = STATE_SYSTEM_FOCUSABLE;
        if overlay {
            root.role = ROLE_SYSTEM_DIALOG
        }
        if view.status.connecting || view.status.ending {
            root.state |= STATE_SYSTEM_BUSY
        }
        if !overlay && view.page == Page::Give {
            root.description = if let Some(state) = view.receiving_label() {
                format!(
                    "{} — {}. {} {}. {}",
                    view.machine,
                    view.text(view.readiness()),
                    view.text("ConnectionStaysVisible"),
                    state,
                    view.text("AuthenticatedControllerNote")
                )
            } else if view.presence.pairing_code.is_some() {
                format!(
                    "{} — {}. {}",
                    view.machine,
                    view.text("ShareCode"),
                    view.text("EnterCodeOnController")
                )
            } else if let Some(warning) = &view.presence.warning {
                format!(
                    "{} — {}. {}",
                    view.machine,
                    view.text(view.readiness()),
                    warning
                )
            } else {
                format!(
                    "{} — {}. {}. {}",
                    view.machine,
                    view.text(view.readiness()),
                    view.text("GiveInstructionOne"),
                    view.text("GiveInstructionTwo")
                        .replace("{0}", &view.machine)
                )
            };
            root.value = format!(
                "{} {}. {} {}.",
                view.text(if view.can_control {
                    "InternetLabel"
                } else {
                    "PrivateNetwork"
                }),
                view.text(if view.support_disabled() {
                    "AdminMaintenanceDisabled"
                } else if view.presence.relay {
                    "Ready"
                } else {
                    "ConnectionOffline"
                }),
                view.text("Sleep"),
                view.text(view.sleep_status())
            );
            if view.presence.scope.is_some() {
                root.value.push_str(&format!(
                    " {}. {}",
                    view.text("WindowsMaintenance"),
                    view.text(view.maintenance_status())
                ));
            }
        }
        if !overlay && let Some(key) = view.status.preference_notice {
            root.description.push(' ');
            root.description.push_str(view.text(key));
        }
        if !overlay && view.page == Page::Connection {
            let mut list = Node::new(
                view.text("ConnectionComputers"),
                ROLE_SYSTEM_LIST,
                view.list_area,
            );
            list.value = view.roster.devices.len().to_string();
            list.description = format!(
                "{}. {}",
                view.text("ConnectionInstructions"),
                view.update_summary()
            );
            if view.status.refreshing {
                list.state = STATE_SYSTEM_BUSY
            }
            if view.list_area.3 <= 0 {
                list.bounds.3 = 1
            }
            tree.nodes.push(list)
        }
        let Rect(x, y, width, height) = view.viewer.chart_bounds;
        if !overlay && width > 0 && height > 0 && y + height > 0 {
            let chart = Node::new(
                &view.viewer.charts.accessible_label(view),
                ROLE_SYSTEM_CHART,
                Rect(x, y.max(0), width, height + y.min(0)),
            );
            tree.nodes.push(chart);
        }
        let source = view.areas.iter().map(|&(b, a)| (b, a, true)).chain(
            disabled
                .iter()
                .filter(|(_, a)| {
                    !overlay
                        || match a {
                            Action::Phone(_) => phone,
                            Action::Device(_) => !phone && !view.modal,
                            _ => false,
                        }
                })
                .map(|&(b, a)| (b, a, false)),
        );
        // Take control deliberately clears the explicit tab stop after every
        // move. Enter and navigation keys then target the selected device.
        let target = if !overlay && view.dropdown == Some(Action::Monitor) {
            Some(Action::MonitorAt(view.viewer.monitor_focus))
        } else if !overlay && view.page == Page::Diagnostics && view.diagnostics.operation().1 {
            Some(Action::Diagnostic(crate::diagnostics::ToolAction::Choose(
                view.diagnostics.operation().0,
            )))
        } else {
            view.focus
        }
        .or_else(|| {
            if view.modal {
                view.dropdown.or(Some(Action::CloseSettings))
            } else if !overlay && view.page == Page::Connection {
                Some(Action::Row(view.roster.selected))
            } else {
                None
            }
        });
        let mut selected_tab = 0;
        for (mut b, a, enabled) in source {
            // Modal backdrops are synthetic hit areas for dismissing a menu.
            if b == bounds && matches!(a, Action::Device(_) | Action::Phone(_)) {
                continue;
            }
            let clip = if matches!(
                a,
                Action::Support
                    | Action::Sharing
                    | Action::Errors
                    | Action::Routing
                    | Action::Wake
                    | Action::WakeSettings
            ) || !overlay
                && matches!(a, Action::Device(_) | Action::Connect | Action::DeviceMenu)
            {
                if view.pane.bounds.2 > 0 {
                    view.pane.bounds
                } else {
                    Rect(
                        0,
                        view.viewer.header,
                        bounds.2,
                        bounds.3 - view.viewer.header - 48,
                    )
                }
            } else {
                bounds
            };
            let right = (b.0 + b.2).min(clip.0 + clip.2);
            let bottom = (b.1 + b.3).min(clip.1 + clip.3);
            b.0 = b.0.max(clip.0);
            b.1 = b.1.max(clip.1);
            b.2 = (right - b.0).max(0);
            b.3 = (bottom - b.1).max(0);
            let Some(mut item) = describe(view, a, b, enabled) else {
                continue;
            };
            if b.2 == 0 || b.3 == 0 {
                item.state |= STATE_SYSTEM_OFFSCREEN;
            }
            let id = tree.nodes.len();
            if enabled && tree.focus == 0 && target == Some(a) {
                tree.focus = id;
            }
            if item.state & STATE_SYSTEM_SELECTED != 0 {
                if item.role == ROLE_SYSTEM_PAGETAB {
                    if a != Action::Take || selected_tab == 0 {
                        selected_tab = id
                    }
                } else {
                    tree.selection = id
                }
            }
            tree.nodes.push(item);
        }
        if tree.selection == 0 {
            tree.selection = selected_tab
        }
        tree
    }
}

// Layout from OleAcc.h. COM holds strong Arc references, one per interface
// pointer. There are no separate child objects for simple list items.
const IID_UNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_DISPATCH: GUID = GUID::from_u128(0x00020400_0000_0000_c000_000000000046);
const IID_ACCESSIBLE: GUID = GUID::from_u128(0x618736e0_3c3d_11cf_810c_00aa00389b71);

#[repr(C)]
struct Accessible {
    vtable: &'static VTable,
    hwnd: isize,
    tree: RwLock<Option<Tree>>,
}
type Raw = *const Accessible;
type Object = *mut *mut c_void;
type V = VARIANT;
type Text = unsafe extern "system" fn(Raw, V, *mut BSTR) -> HRESULT;
type Property = unsafe extern "system" fn(Raw, V, *mut V) -> HRESULT;
type Setter = unsafe extern "system" fn(Raw, V, BSTR) -> HRESULT;
#[repr(C)]
struct VTable {
    query: unsafe extern "system" fn(Raw, *const GUID, Object) -> HRESULT,
    add_ref: unsafe extern "system" fn(Raw) -> u32,
    release: unsafe extern "system" fn(Raw) -> u32,
    type_info_count: unsafe extern "system" fn(Raw, *mut u32) -> HRESULT,
    type_info: unsafe extern "system" fn(Raw, u32, u32, Object) -> HRESULT,
    ids: unsafe extern "system" fn(Raw, *const GUID, *mut *mut u16, u32, u32, *mut i32) -> HRESULT,
    invoke: unsafe extern "system" fn(
        Raw,
        i32,
        *const GUID,
        u32,
        u16,
        *mut c_void,
        *mut V,
        *mut c_void,
        *mut u32,
    ) -> HRESULT,
    parent: unsafe extern "system" fn(Raw, Object) -> HRESULT,
    count: unsafe extern "system" fn(Raw, *mut i32) -> HRESULT,
    child: unsafe extern "system" fn(Raw, V, Object) -> HRESULT,
    name: Text,
    value: Text,
    description: Text,
    role: Property,
    state: Property,
    help: Text,
    help_topic: unsafe extern "system" fn(Raw, *mut BSTR, V, *mut i32) -> HRESULT,
    shortcut: Text,
    focus: unsafe extern "system" fn(Raw, *mut V) -> HRESULT,
    selection: unsafe extern "system" fn(Raw, *mut V) -> HRESULT,
    default_action: Text,
    select: unsafe extern "system" fn(Raw, i32, V) -> HRESULT,
    location: unsafe extern "system" fn(Raw, *mut i32, *mut i32, *mut i32, *mut i32, V) -> HRESULT,
    navigate: unsafe extern "system" fn(Raw, i32, V, *mut V) -> HRESULT,
    hit_test: unsafe extern "system" fn(Raw, i32, i32, *mut V) -> HRESULT,
    do_action: unsafe extern "system" fn(Raw, V) -> HRESULT,
    put_name: Setter,
    put_value: Setter,
}
static TABLE: VTable = VTable {
    query,
    add_ref,
    release,
    type_info_count,
    type_info,
    ids,
    invoke,
    parent,
    count,
    child,
    name: get_text::<0>,
    value: get_text::<1>,
    description: get_text::<2>,
    role: get_property::<false>,
    state: get_property::<true>,
    help: get_text::<4>,
    help_topic,
    shortcut: get_text::<3>,
    focus: get_id::<false>,
    selection: get_id::<true>,
    default_action: get_text::<4>,
    select,
    location,
    navigate,
    hit_test,
    do_action,
    put_name: reject,
    put_value: reject,
};

unsafe extern "system" fn query(ptr: Raw, iid: *const GUID, out: Object) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() }
    if iid.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if ![IID_UNKNOWN, IID_DISPATCH, IID_ACCESSIBLE].iter().any(|g| {
        g.data1 == id.data1 && g.data2 == id.data2 && g.data3 == id.data3 && g.data4 == id.data4
    }) {
        return E_NOINTERFACE;
    }
    unsafe {
        add_ref(ptr);
        *out = ptr.cast_mut().cast()
    }
    S_OK
}
unsafe extern "system" fn add_ref(ptr: Raw) -> u32 {
    unsafe { Arc::increment_strong_count(ptr) };
    let hold = std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(ptr) });
    Arc::strong_count(&hold) as u32
}
unsafe extern "system" fn release(ptr: Raw) -> u32 {
    let hold = unsafe { Arc::from_raw(ptr) };
    Arc::strong_count(&hold).saturating_sub(1) as u32
}
unsafe extern "system" fn type_info_count(_: Raw, count: *mut u32) -> HRESULT {
    if count.is_null() {
        return E_POINTER;
    }
    unsafe { *count = 0 }
    S_OK
}
unsafe extern "system" fn type_info(_: Raw, _: u32, _: u32, out: Object) -> HRESULT {
    if !out.is_null() {
        unsafe { *out = null_mut() }
    }
    DISP_E_BADINDEX
}
unsafe extern "system" fn ids(
    _: Raw,
    _: *const GUID,
    _: *mut *mut u16,
    _: u32,
    _: u32,
    _: *mut i32,
) -> HRESULT {
    DISP_E_UNKNOWNNAME
}
unsafe extern "system" fn invoke(
    _: Raw,
    _: i32,
    _: *const GUID,
    _: u32,
    _: u16,
    _: *mut c_void,
    _: *mut V,
    _: *mut c_void,
    _: *mut u32,
) -> HRESULT {
    DISP_E_MEMBERNOTFOUND
}

impl Accessible {
    fn read<T>(&self, f: impl FnOnce(&Tree) -> Result<T, HRESULT>) -> Result<T, HRESULT> {
        let lock = self.tree.read().unwrap_or_else(|e| e.into_inner());
        f(lock.as_ref().ok_or(RPC_E_DISCONNECTED)?)
    }
}
fn number(v: V) -> Result<i32, HRESULT> {
    let inner = unsafe { v.Anonymous.Anonymous };
    if inner.vt != VT_I4 {
        return Err(E_INVALIDARG);
    }
    Ok(unsafe { inner.Anonymous.lVal })
}
fn integer(n: i32) -> V {
    let mut value = V::default();
    value.Anonymous.Anonymous.vt = VT_I4;
    value.Anonymous.Anonymous.Anonymous.lVal = n;
    value
}
unsafe extern "system" fn parent(ptr: Raw, out: Object) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() }
    let this = unsafe { &*ptr };
    if let Err(code) = this.read(|_| Ok(())) {
        return code;
    }
    unsafe { CreateStdAccessibleObject(this.hwnd as HWND, OBJID_WINDOW, &IID_ACCESSIBLE, out) }
}
unsafe extern "system" fn count(ptr: Raw, out: *mut i32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = 0 }
    match unsafe { &*ptr }.read(|t| Ok(t.nodes.len().saturating_sub(1) as i32)) {
        Ok(n) => {
            unsafe { *out = n };
            S_OK
        }
        Err(code) => code,
    }
}
unsafe extern "system" fn child(ptr: Raw, index: V, out: Object) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() }
    match unsafe { &*ptr }.read(|t| t.child(number(index)?).map(|_| ())) {
        Ok(()) => S_FALSE,
        Err(code) => code,
    }
}
unsafe extern "system" fn get_text<const FIELD: u8>(ptr: Raw, index: V, out: *mut BSTR) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() }
    let result = unsafe { &*ptr }.read(|tree| {
        let node = tree.child(number(index)?)?;
        let text = match FIELD {
            0 => node.name.as_str(),
            1 => node.value.as_str(),
            2 => node.description.as_str(),
            3 => node.shortcut,
            _ => "",
        };
        Ok(text
            .chars()
            .filter(|c| !c.is_control())
            .take(2048)
            .collect::<String>()
            .encode_utf16()
            .collect::<Vec<_>>())
    });
    let text = match result {
        Ok(text) => text,
        Err(code) => return code,
    };
    if text.is_empty() {
        return S_FALSE;
    }
    let allocated = unsafe { SysAllocStringLen(text.as_ptr(), text.len() as u32) };
    if allocated.is_null() {
        return E_OUTOFMEMORY;
    }
    unsafe { *out = allocated }
    S_OK
}
unsafe extern "system" fn get_property<const STATE: bool>(
    ptr: Raw,
    index: V,
    out: *mut V,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = V::default() }
    let this = unsafe { &*ptr };
    let mut value = match this.read(|tree| {
        let i = number(index)?;
        if STATE {
            tree.state(i)
        } else {
            Ok(tree.child(i)?.role)
        }
    }) {
        Ok(n) => n,
        Err(code) => return code,
    };
    if STATE && this.hwnd != 0 {
        let hwnd = this.hwnd as HWND;
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            value |= STATE_SYSTEM_INVISIBLE
        }
        if unsafe { IsIconic(hwnd) } != 0 {
            value |= STATE_SYSTEM_OFFSCREEN
        }
    }
    unsafe { *out = integer(value as i32) }
    S_OK
}
unsafe extern "system" fn help_topic(_: Raw, file: *mut BSTR, _: V, topic: *mut i32) -> HRESULT {
    if !file.is_null() {
        unsafe { *file = null_mut() }
    }
    if !topic.is_null() {
        unsafe { *topic = 0 }
    }
    S_FALSE
}
unsafe extern "system" fn get_id<const SELECT: bool>(ptr: Raw, out: *mut V) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = V::default() }
    match unsafe { &*ptr }.read(|tree| {
        Ok(if SELECT {
            (tree.selection != 0).then_some(tree.selection)
        } else {
            tree.focused.then_some(tree.focus)
        })
    }) {
        Ok(Some(id)) => {
            unsafe { *out = integer(id as i32) };
            S_OK
        }
        Ok(None) => S_FALSE,
        Err(code) => code,
    }
}
unsafe extern "system" fn location(
    ptr: Raw,
    x: *mut i32,
    y: *mut i32,
    w: *mut i32,
    h: *mut i32,
    index: V,
) -> HRESULT {
    if x.is_null() || y.is_null() || w.is_null() || h.is_null() {
        return E_POINTER;
    }
    unsafe {
        *x = 0;
        *y = 0;
        *w = 0;
        *h = 0;
    }
    let this = unsafe { &*ptr };
    let rect = match this.read(|tree| Ok(tree.child(number(index)?)?.bounds.scaled(tree.dpi))) {
        Ok(b) => b,
        Err(code) => return code,
    };
    let mut pos = POINT {
        x: rect.left,
        y: rect.top,
    };
    if this.hwnd != 0 && unsafe { ClientToScreen(this.hwnd as HWND, &mut pos) } == 0 {
        return E_FAIL;
    }
    unsafe {
        *x = pos.x;
        *y = pos.y;
        *w = rect.right - rect.left;
        *h = rect.bottom - rect.top;
    }
    S_OK
}
unsafe extern "system" fn navigate(ptr: Raw, direction: i32, from: V, out: *mut V) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = V::default() }
    match unsafe { &*ptr }.read(|tree| tree.navigate(number(from)?, direction as u32)) {
        Ok(Some(id)) => {
            unsafe { *out = integer(id) };
            S_OK
        }
        Ok(None) => S_FALSE,
        Err(code) => code,
    }
}
unsafe extern "system" fn hit_test(ptr: Raw, x: i32, y: i32, out: *mut V) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = V::default() }
    let this = unsafe { &*ptr };
    let mut pt = POINT { x, y };
    if this.hwnd != 0 && unsafe { ScreenToClient(this.hwnd as HWND, &mut pt) } == 0 {
        return E_FAIL;
    }
    match this.read(|tree| Ok(tree.hit(pt))) {
        Ok(Some(id)) => {
            unsafe { *out = integer(id as i32) };
            S_OK
        }
        Ok(None) => S_FALSE,
        Err(code) => code,
    }
}
unsafe extern "system" fn select(_: Raw, _: i32, _: V) -> HRESULT {
    E_NOTIMPL
}
unsafe extern "system" fn do_action(_: Raw, _: V) -> HRESULT {
    E_NOTIMPL
}
unsafe extern "system" fn reject(_: Raw, _: V, _: BSTR) -> HRESULT {
    E_NOTIMPL
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        model::{Device, Roster},
        preferences::Language,
    };

    pub(crate) fn test_view() -> View {
        View {
            machine: "Demo".into(),
            language: Language::French,
            page: Page::Connection,
            can_control: true,
            allow_power: true,
            lan_only: false,
            root: Default::default(),
            prefs: Default::default(),
            user_admin: false,
            presence: Default::default(),
            updates: Default::default(),
            devices: Default::default(),
            phone: Default::default(),
            files: Default::default(),
            diagnostics: Default::default(),
            viewer: Default::default(),
            chat: Default::default(),
            status: Default::default(),
            advanced: false,
            errors: false,
            routing: false,
            right_scroll: 0,
            give_scroll: 0,
            modal: false,
            dropdown: None,
            modal_offset: (0, 0),
            settings_ui: Default::default(),
            pointer: None,
            pressed: None,
            focus: Some(Action::Row(1)),
            pane: Default::default(),
            areas: vec![
                (Rect(8, 93, 200, 45), Action::Page(Page::Give)),
                (Rect(16, 144, 186, 42), Action::Take),
                (Rect(8, 225, 202, 45), Action::Page(Page::Connection)),
                (Rect(250, 220, 440, 48), Action::Row(0)),
                (Rect(250, 268, 440, 48), Action::Row(1)),
            ],
            list_area: Rect(250, 220, 440, 96),
            viewer_area: Rect::default(),
            body_height: 0,
            full: false,
            roster: Roster {
                missing: None,
                devices: ["Alpha", "Beta"]
                    .into_iter()
                    .map(|name| Device {
                        name: name.into(),
                        fingerprint: "not displayed".into(),
                        online: true,
                        state: "ConnectionOnline",
                        message: "not displayed".into(),
                        ..Default::default()
                    })
                    .collect(),
                selected: 1,
                visible: 2,
                first: 0,
            },
        }
    }

    #[test]
    fn incoming_support_announces_duration_instead_of_waiting_steps() {
        let mut v = test_view();
        v.page = Page::Give;
        v.presence.receiving = true;
        for (minutes, text) in [(0, "à l’instant"), (14, "14 min"), (63, "1 h 03")] {
            v.presence.receiving_minutes = Some(minutes);
            let tree = Tree::from_view(&v, Rect(0, 0, 1280, 800), 96, &[]);
            let description = &tree.nodes[0].description;
            assert!(description.contains(text));
            assert!(description.contains(v.text("AuthenticatedControllerNote")));
            assert!(!description.contains(v.text("GiveInstructionOne")));
        }
    }

    #[test]
    fn devices_with_the_same_name_announce_only_the_connected_identity() {
        let mut v = test_view();
        v.roster.devices[0].name = v.roster.devices[1].name.clone();
        v.roster.devices[0].fingerprint = "one".into();
        v.roster.devices[1].fingerprint = "two".into();
        v.status.connected = true;
        v.status.remote = v.roster.devices[1].name.clone();
        v.status.remote_id = "two".into();
        let node = |a| describe(&v, a, Rect(0, 0, 160, 40), true).unwrap();
        assert_ne!(node(Action::Row(0)).value, v.text("Connected"));
        assert_eq!(node(Action::Row(1)).value, v.text("Connected"));
        assert_eq!(node(Action::Connect).name, v.text("Connected"));
    }

    #[test]
    fn read_only_client_marshals_focus_selection_position_and_state() {
        let _apartment = start();
        let view = test_view();
        let mut tree = Tree::from_view(
            &view,
            Rect(0, 0, 1100, 780),
            144,
            &[(Rect(600, 150, 124, 40), Action::UpdateAll)],
        );
        tree.focused = true;
        let row = tree.focus as i32;
        assert_eq!(row as usize, tree.selection);
        assert!(
            tree.nodes
                .iter()
                .all(|n| !format!("{n:?}").contains("not displayed"))
        );
        assert_eq!(tree.child(row).unwrap().description, "2 / 2");
        assert!(tree.child(row + 1).unwrap().state & STATE_SYSTEM_UNAVAILABLE != 0);
        let object = Arc::new(Accessible {
            vtable: &TABLE,
            hwnd: 0,
            tree: RwLock::new(Some(tree)),
        });
        let raw = Arc::into_raw(object.clone());
        // Marshal an in-memory synthetic tree. No application HWND, remote
        // process, keyboard, screen capture, network or profile is required.
        unsafe {
            let result = LresultFromObject(&IID_ACCESSIBLE, 0, raw.cast_mut().cast());
            assert!(result > 0, "marshal returned {result:x}");
            drop(Arc::from_raw(raw));
            let mut reader = null_mut();
            assert_eq!(
                ObjectFromLresult(result, &IID_ACCESSIBLE, 0, &mut reader),
                S_OK
            );
            let ptr = reader as Raw;
            let v = (*ptr).vtable;
            let mut count = 0;
            assert_eq!((v.count)(ptr, &mut count), S_OK);
            assert_eq!(count, row + 1);
            let mut ids = vec![V::default(); count as usize];
            let mut returned = 0;
            assert_eq!(
                AccessibleChildren(reader, 0, count, ids.as_mut_ptr(), &mut returned),
                S_OK
            );
            assert_eq!(returned, count);
            assert!(
                ids.into_iter()
                    .zip(1..=count)
                    .all(|(item, id)| number(item) == Ok(id))
            );
            let mut value = V::default();
            for prop in [v.focus, v.selection] {
                assert_eq!(prop(ptr, &mut value), S_OK);
                assert_eq!(number(value), Ok(row));
            }
            assert_eq!((v.role)(ptr, integer(row), &mut value), S_OK);
            assert_eq!(number(value), Ok(ROLE_SYSTEM_LISTITEM as i32));
            assert_eq!((v.state)(ptr, integer(row), &mut value), S_OK);
            let state = number(value).unwrap() as u32;
            assert_ne!(state & STATE_SYSTEM_FOCUSED, 0);
            assert_ne!(state & STATE_SYSTEM_SELECTED, 0);
            let mut name: BSTR = null();
            assert_eq!((v.name)(ptr, integer(row), &mut name), S_OK);
            assert_eq!(
                String::from_utf16_lossy(std::slice::from_raw_parts(
                    name,
                    SysStringLen(name) as usize
                )),
                "Beta"
            );
            SysFreeString(name);
            let (mut x, mut y, mut w, mut h) = (0, 0, 0, 0);
            assert_eq!(
                (v.location)(ptr, &mut x, &mut y, &mut w, &mut h, integer(row)),
                S_OK
            );
            assert_eq!((x, y, w, h), (375, 402, 660, 72));
            assert_eq!((v.hit_test)(ptr, x + w - 1, y + h - 1, &mut value), S_OK);
            assert_eq!(number(value), Ok(row));
            assert_eq!(
                (v.navigate)(ptr, NAVDIR_PREVIOUS as i32, integer(row), &mut value),
                S_OK
            );
            assert_eq!(number(value), Ok(row - 1));
            assert_eq!((v.role)(ptr, integer(-1), &mut value), E_INVALIDARG);
            assert_eq!((v.do_action)(ptr, integer(row)), E_NOTIMPL);
            assert_eq!((v.select)(ptr, 0, integer(row)), E_NOTIMPL);
            *object.tree.write().unwrap() = None;
            assert_eq!((v.count)(ptr, &mut count), RPC_E_DISCONNECTED);
            (v.release)(ptr);
        }
    }
    #[test]
    fn viewer_chart_exposes_latest_values_and_monitor_focus_without_picture_data() {
        let mut v = test_view();
        v.page = Page::Screen;
        v.viewer.chart_bounds = Rect(240, 96, 720, 66);
        v.viewer
            .charts
            .accept(&serde_json::json!({"cpuPercentTotalMachine":42,"diskBusyPercent":0}));
        v.viewer.monitors = vec![(0, true), (2, false)];
        v.viewer.monitor_focus = 1;
        v.dropdown = Some(Action::Monitor);
        v.areas.truncate(1);
        v.areas.extend([
            (Rect(300, 184, 139, 30), Action::Monitor),
            (Rect(300, 214, 139, 24), Action::MonitorAt(0)),
            (Rect(300, 238, 139, 24), Action::MonitorAt(1)),
        ]);
        let tree = Tree::from_view(&v, Rect(0, 0, 1280, 860), 96, &[]);
        let chart = tree
            .nodes
            .iter()
            .find(|node| node.role == ROLE_SYSTEM_CHART)
            .unwrap();
        assert_eq!(chart.bounds, v.viewer.chart_bounds);
        assert_eq!(chart.name, "CPU 42%, RAM —, Disque 0%, GPU —");
        assert_eq!(tree.nodes[tree.focus].name, v.monitor_label(1));
        assert_eq!(tree.nodes[tree.selection].name, v.monitor_label(0));
    }

    #[test]
    fn modal_replaces_background_and_focus_announcements_follow_selection() {
        let mut view = test_view();
        let b = Rect(0, 0, 1100, 780);
        let mut old = Tree::from_view(&view, b, 96, &[]);
        old.focused = true;
        view.roster.select(0);
        view.focus = None;
        let mut tree = Tree::from_view(&view, b, 96, &[]);
        tree.focused = true;
        let changes = tree.changes(&old);
        assert!(changes.contains(&(EVENT_OBJECT_FOCUS, tree.focus as i32)));
        assert!(changes.contains(&(EVENT_OBJECT_SELECTION, tree.selection as i32)));
        assert!(tree.changes(&tree).is_empty());
        view.modal = true;
        view.focus = Some(Action::Theme);
        view.dropdown = Some(Action::Theme);
        view.areas = vec![
            (Rect(300, 170, 300, 30), Action::Theme),
            (Rect(300, 200, 300, 24), Action::SetChoice(0)),
        ];
        let tree = Tree::from_view(&view, b, 96, &[(Rect(1, 2, 3, 4), Action::UpdateAll)]);
        assert_eq!(tree.nodes.len(), 3);
        assert_eq!(tree.nodes[0].role, ROLE_SYSTEM_DIALOG);
        assert_eq!(tree.nodes[1].value, view.text("SystemDefault"));
        assert_ne!(tree.nodes[1].state & STATE_SYSTEM_EXPANDED, 0);
        assert_eq!(tree.selection, 2);
        let code = describe(
            &view,
            Action::Phone(crate::phone::PhoneAction::Code),
            b,
            true,
        )
        .unwrap();
        assert_ne!(code.state & STATE_SYSTEM_PROTECTED, 0);
        assert!(code.value.is_empty());
        let operation = describe(
            &view,
            Action::Diagnostic(crate::diagnostics::ToolAction::Operations),
            b,
            true,
        )
        .unwrap();
        assert_eq!(operation.value, "status");
        assert_ne!(operation.state & STATE_SYSTEM_COLLAPSED, 0);
        let refresh = describe(
            &view,
            Action::Diagnostic(crate::diagnostics::ToolAction::Refresh),
            b,
            true,
        )
        .unwrap();
        assert_eq!(refresh.shortcut, "F5");
        let transcript = describe(
            &view,
            Action::ChatPanel(crate::chat::PanelAction::Transcript),
            b,
            true,
        )
        .unwrap();
        assert_eq!(transcript.state, STATE_SYSTEM_READONLY);
        assert!(transcript.value.is_empty());
    }
}
