//! File tools live only for a currently shared Windows desktop. A worker
//! captures that desktop *before* opening a dialog. Its messages also carry
//! the session generation and a local sequence, so a late reply cannot paint
//! another person's file list or resume a transfer on a different desktop.
#[path = "file_drop.rs"]
mod dropped;
#[path = "virtual_drop.rs"]
mod virtual_drop;
use crate::{
    App, Event, clipboard,
    draw::*,
    model::*,
    preferences::{Language, read_json, write_file},
};
use rd_controller::{Session, TransferProgress};
use rd_update_ui::{Tracker, format_eta};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashSet},
    ffi::OsString,
    fs, io,
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr::null,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering as AtomicOrder},
        mpsc::Sender,
    },
    thread,
    time::{Duration, Instant},
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
use windows_sys::Win32::{
    Foundation::{HWND, SYSTEMTIME},
    Globalization::{
        CompareStringEx, DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, NORM_IGNORECASE,
        TIME_NOSECONDS,
    },
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

const LIMIT: usize = 10_000;
const COL: [&str; 4] = ["name", "type", "size", "modified"];
const LABEL: [&str; 4] = ["Name", "FileType", "Size", "Modified"];
const HEADER: i32 = 27;
const ROW: i32 = 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileAction {
    Path,
    Selected,
    Go,
    Parent,
    Refresh,
    Upload,
    Folder,
    Download,
    Cancel,
    Row(usize),
    Column(usize),
}

pub struct FileResult {
    operation: u64,
    result: io::Result<Reply>,
}
enum Reply {
    Listed(String, Vec<Entry>),
    DropResolved(String, Option<rd_controller::DesktopDrop>),
    DropList(Vec<String>),
    DropItem(usize, bool),
    DragReady(Vec<String>, std::sync::mpsc::Sender<()>),
    DragEnd(Vec<usize>),
    Progress(String, TransferProgress),
    Uploaded(Option<io::Error>),
    Downloaded,
    Dismissed,
}
impl Task {
    fn allowed(&self, view_only: bool) -> bool {
        !view_only || matches!(self, Self::List(_))
    }
}
enum Task {
    List(String),
    Upload(String, bool),
    Drop(dropped::Batch),
    Export(virtual_drop::Selection, PathBuf),
    Download(Vec<Entry>),
}

#[derive(Clone, Debug)]
struct Entry {
    name: String,
    path: String,
    folder: bool,
    size: Option<u64>,
    date: Option<OffsetDateTime>,
    index: usize,
}

#[derive(Clone)]
struct Layout {
    width: [i32; 4],
    order: [usize; 4],
}
impl Default for Layout {
    fn default() -> Self {
        Self {
            width: [330, 100, 105, 220],
            order: [0, 1, 2, 3],
        }
    }
}
impl Layout {
    fn normalized(raw: &Value) -> Self {
        let mut layout = Self::default();
        let mut saved = Vec::new();
        let mut seen = HashSet::new();
        if let Some(rows) = raw.as_array() {
            for row in rows {
                let Some(i) = COL.iter().position(|&id| row["Id"] == id) else {
                    continue;
                };
                if !seen.insert(i) {
                    continue;
                }
                let order = row["Order"].as_u64().unwrap_or(u64::MAX);
                saved.push((order, i));
                if let Some(w) = row["Width"]
                    .as_f64()
                    .filter(|v| (32.0..=4000.0).contains(v))
                {
                    layout.width[i] = w.round_ties_even() as i32;
                }
            }
        }
        saved.sort_by_key(|r| r.0);
        for (i, column) in saved
            .into_iter()
            .map(|r| r.1)
            .chain((0..4).filter(|k| !seen.contains(k)))
            .enumerate()
        {
            layout.order[i] = column;
        }
        layout
    }
    fn save(&self, root: &Path) {
        let rows: Vec<_> = (0..4)
            .map(|i| {
                json!({"Id":COL[i],"Width":self.width[i],
            "Order":self.order.iter().position(|k|*k==i)})
            })
            .collect();
        let _ = write_file(
            root.join("tables/remoteFiles.json"),
            Value::Array(rows).to_string().as_bytes(),
        );
    }
    fn position(&self, x: i32) -> usize {
        let mut edge = 0;
        for (i, &col) in self.order.iter().enumerate() {
            edge += self.width[col];
            if x < edge {
                return i;
            }
        }
        3
    }
    fn edges(&self) -> [i32; 4] {
        let mut right = 0;
        self.order.map(|col| {
            right += self.width[col];
            right
        })
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Export(usize, i32, i32),
    Resize(usize, i32, i32),
    Reorder(usize, i32, usize),
    Scroll(bool, i32, i32),
}

#[derive(Default)]
struct Edit {
    value: String,
    caret: usize,
    anchor: usize,
    high: Option<u16>,
}
impl Edit {
    fn set(&mut self, value: String) {
        self.caret = value.len();
        self.anchor = self.caret;
        self.value = value;
        self.high = None;
    }
    fn range(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    fn replace(&mut self, text: &str) {
        let range = self.range();
        if text.chars().any(|c| c.is_control())
            || self.value.len() - range.len() + text.len() > 32767 * 4
        {
            return;
        }
        self.caret = range.start + text.len();
        self.anchor = self.caret;
        self.value.replace_range(range, text);
    }
    fn key(&mut self, key: u16, ctrl: bool, shift: bool, hwnd: HWND) -> bool {
        let left = self.value[..self.caret]
            .char_indices()
            .last()
            .map_or(0, |(i, _)| i);
        let right = self.caret
            + self.value[self.caret..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        match key {
            VK_A if ctrl => {
                self.anchor = 0;
                self.caret = self.value.len();
            }
            VK_C | VK_X if ctrl => {
                let selected = &self.value[self.range()];
                if !selected.is_empty()
                    && clipboard::write_text(hwnd, selected).is_ok()
                    && key == VK_X
                {
                    self.replace("");
                }
            }
            VK_V if ctrl => {
                if let Ok(text) = clipboard::read_text(hwnd) {
                    self.replace(text.trim());
                }
            }
            VK_BACK | VK_DELETE => {
                if self.range().is_empty() {
                    self.anchor = if key == VK_BACK { left } else { right };
                }
                self.replace("");
            }
            VK_HOME | VK_END | VK_LEFT | VK_RIGHT => {
                self.caret = match key {
                    VK_HOME => 0,
                    VK_END => self.value.len(),
                    VK_LEFT if !shift && !self.range().is_empty() => self.range().start,
                    VK_RIGHT if !shift && !self.range().is_empty() => self.range().end,
                    VK_LEFT => left,
                    _ => right,
                };
                if !shift {
                    self.anchor = self.caret;
                }
            }
            VK_SPACE => (),
            _ => return false,
        }
        true
    }
    fn input(&mut self, unit: u16) {
        if (0xd800..=0xdbff).contains(&unit) {
            self.high = Some(unit);
            return;
        }
        let mut units = self.high.take().into_iter().chain([unit]);
        for ch in char::decode_utf16(&mut units).flatten() {
            if !ch.is_control() {
                self.replace(ch.encode_utf8(&mut [0; 4]));
            }
        }
    }
}

#[derive(Default)]
struct Transfer {
    journal_copy: bool,
    name: String,
    details: String,
    meter: Option<Tracker>,
    done: u64,
    total: u64,
    verified: bool,
    started: Option<Instant>,
}

#[derive(Default)]
pub struct Files {
    rows: Vec<Entry>,
    selected: BTreeSet<usize>,
    cursor: usize,
    anchor: usize,
    first: usize,
    capacity: usize,
    horizontal: i32,
    layout: Layout,
    restored: bool,
    sort: usize,
    descending: bool,
    grid: Rect,
    vertical: Rect,
    across: Rect,
    drag: Option<Drag>,
    directory: String,
    edit: Edit,
    loaded: bool,
    loading: bool,
    error: bool,
    operation: u64,
    cancel: Option<Arc<AtomicBool>>,
    // Keep the original desktop identity across the listing, pickers,
    // confirmations and retries, even if Windows reuses a generation.
    scope: Option<Session>,
    transfer: Transfer,
    drops: dropped::Drops,
}
impl Drop for Files {
    fn drop(&mut self) {
        self.stop();
    }
}
impl Files {
    pub(crate) fn row_selected(&self, index: usize) -> bool {
        self.selected.contains(&index)
    }

    fn stop(&self) {
        if let Some(token) = &self.cancel {
            token.store(true, AtomicOrder::Release);
        }
    }
    pub fn reset(&mut self) {
        self.stop();
        let order = (
            self.operation.wrapping_add(1),
            self.layout.clone(),
            self.restored,
            self.sort,
            self.descending,
        );
        *self = Self::default();
        (
            self.operation,
            self.layout,
            self.restored,
            self.sort,
            self.descending,
        ) = order;
    }
    fn ready(&self) -> bool {
        self.cancel.is_none() && !self.drops.busy() && self.drop_ready()
    }
    fn drop_ready(&self) -> bool {
        self.loaded && self.edit.value.trim().eq_ignore_ascii_case(&self.directory)
    }
    fn selected_text(&self, l: Language) -> String {
        match self.selected.len() {
            0 => String::new(),
            1 => self
                .selected
                .first()
                .and_then(|i| self.rows.get(*i))
                .map(|r| r.path.clone())
                .unwrap_or_default(),
            n => l.text("ItemCount").replace("{0}", &n.to_string()),
        }
    }
    fn select(&mut self, i: usize, ctrl: bool, shift: bool) {
        if i >= self.rows.len() {
            return;
        }
        if !ctrl {
            self.selected.clear();
        }
        if shift {
            self.selected
                .extend(i.min(self.anchor)..=i.max(self.anchor));
        } else {
            if !self.selected.insert(i) {
                self.selected.remove(&i);
            }
            self.anchor = i;
        }
        self.cursor = i;
        self.reveal();
    }
    fn reveal(&mut self) {
        self.first = self
            .first
            .min(self.cursor)
            .max((self.cursor + 1).saturating_sub(self.capacity.max(1)));
    }
    fn sort(&mut self) {
        let column = self.sort;
        let descending = self.descending;
        let ids: HashSet<_> = self
            .selected
            .iter()
            .filter_map(|&i| self.rows.get(i).map(|r| r.index))
            .collect();
        let focus = self.rows.get(self.cursor).map(|r| r.index);
        self.rows.sort_by(|a, b| {
            let compare = |order: Ordering| if descending { order.reverse() } else { order };
            let optional = |left: Option<i128>, right: Option<i128>| match (left, right) {
                (Some(a), Some(b)) => compare(a.cmp(&b)),
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (None, None) => Ordering::Equal,
            };
            let order = match column {
                1 => compare(b.folder.cmp(&a.folder)),
                2 => optional(a.size.map(i128::from), b.size.map(i128::from)),
                3 => optional(
                    a.date.map(|v| v.unix_timestamp_nanos()),
                    b.date.map(|v| v.unix_timestamp_nanos()),
                ),
                _ => compare(name_cmp(&a.name, &b.name)),
            };
            order.then(a.index.cmp(&b.index))
        });
        self.selected = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| ids.contains(&r.index).then_some(i))
            .collect();
        self.cursor = self
            .rows
            .iter()
            .position(|r| Some(r.index) == focus)
            .unwrap_or_default();
        self.anchor = self.cursor;
        if !self.selected.is_empty() {
            self.reveal();
        }
    }
    fn listed(&mut self, directory: String, rows: Vec<Entry>) {
        let keep: HashSet<_> = self
            .selected
            .iter()
            .filter_map(|&i| self.rows.get(i).map(|r| r.path.to_uppercase()))
            .collect();
        self.rows = rows;
        self.selected = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| keep.contains(&r.path.to_uppercase()).then_some(i))
            .collect();
        self.cursor = self.selected.first().copied().unwrap_or_default();
        self.directory = directory;
        self.edit.set(self.directory.clone());
        self.sort();
        if self.selected.is_empty() {
            self.cursor = 0;
            self.anchor = 0;
        }
        self.first = self
            .first
            .min(self.rows.len().saturating_sub(self.capacity));
        self.loaded = true;
        self.error = false;
    }
}
fn name_cmp(a: &str, b: &str) -> Ordering {
    // Match CurrentCultureIgnoreCase in the existing Windows file table.
    let compared = unsafe {
        CompareStringEx(
            null(),
            NORM_IGNORECASE,
            wide(a).as_ptr(),
            -1,
            wide(b).as_ptr(),
            -1,
            null(),
            null(),
            0,
        )
    };
    if compared == 0 {
        a.to_uppercase().cmp(&b.to_uppercase())
    } else {
        compared.cmp(&2)
    }
}

fn parent(path: &str) -> &str {
    Path::new(path)
        .parent()
        .and_then(Path::to_str)
        .unwrap_or(path)
}
fn down(key: u16) -> bool {
    unsafe { GetKeyState(key as i32) < 0 }
}
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid file or folder in the transfer.",
    )
}
fn text(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(invalid)
}

fn format_size(l: Language, size: u64) -> String {
    if size < 1 << 20 {
        return l
            .text("Kibibytes")
            .replace("{0:F0}", &format!("{:.0}", size as f64 / 1024.));
    }
    let mut mib = format!("{:.1}", size as f64 / 1048576.);
    if matches!(l.resolved(), Language::French | Language::Spanish) {
        mib = mib.replace('.', ",");
    }
    l.text("Mebibytes").replace("{0:F1}", &mib)
}
fn local_date(timestamp: OffsetDateTime) -> String {
    let t = timestamp.to_offset(UtcOffset::local_offset_at(timestamp).unwrap_or(UtcOffset::UTC));
    let input = SYSTEMTIME {
        wYear: t.year() as u16,
        wMonth: t.month() as u16,
        wDay: t.day() as u16,
        wHour: t.hour() as u16,
        wMinute: t.minute() as u16,
        ..Default::default()
    };
    let mut date = [0u16; 128];
    let mut clock = [0u16; 128];
    unsafe {
        let d = GetDateFormatEx(
            null(),
            DATE_SHORTDATE,
            &input,
            null(),
            date.as_mut_ptr(),
            128,
            null(),
        );
        let c = GetTimeFormatEx(
            null(),
            TIME_NOSECONDS,
            &input,
            null(),
            clock.as_mut_ptr(),
            128,
        );
        if d <= 0 || c <= 0 {
            return "—".into();
        }
        format!(
            "{} {}",
            String::from_utf16_lossy(&date[..d as usize - 1]),
            String::from_utf16_lossy(&clock[..c as usize - 1])
        )
    }
}
impl Transfer {
    fn details(&self, l: Language) -> String {
        let Some(meter) = &self.meter else {
            return self.details.clone();
        };
        if self.done >= self.total {
            return l.text("VerifyingFileTransfer").into();
        }
        let m = meter.snapshot();
        let speed = meter
            .bytes_per_second()
            .map(|r| format!("{}/s", format_size(l, r as u64)))
            .unwrap_or_else(|| "—".into());
        let remaining = m
            .remaining
            .map(format_eta)
            .unwrap_or_else(|| l.text("CalculatingTransferEta").into());
        l.text("FileTransferNumbers")
            .replace("{0}", &m.percent.unwrap_or_default().to_string())
            .replace("{1}", &format_size(l, self.done))
            .replace("{2}", &format_size(l, self.total))
            .replace("{3}", &speed)
            .replace("{4}", &remaining)
    }
}
fn edit_box(
    c: &Canvas,
    b: Rect,
    value: &str,
    placeholder: &str,
    edit: Option<&Edit>,
    enabled: bool,
) {
    let p = c.colors;
    c.fill(b, if edit.is_some() { TEAL } else { p.border });
    c.fill(b.inset(1, 1), if enabled { p.surface } else { p.input });
    let bounds = b.inset(5, 1);
    let clip = c.clip(bounds);
    if value.is_empty() {
        c.text(bounds, placeholder, 15, false, p.muted, LEFT);
    }
    if let Some(e) = edit {
        let measure = |n| c.measure(&value[..n], 15, false, 0).0;
        let caret = measure(e.caret);
        let x = bounds.0 - (caret - bounds.2 + 3).max(0);
        let selection = e.range();
        let left = measure(selection.start);
        let width = measure(selection.end) - left;
        if width > 0 {
            c.fill(
                Rect(x + left, bounds.1 + 2, width, bounds.3 - 4),
                if p.dark { 0x23536a } else { 0xb9e8f4 },
            );
        }
        c.text(
            Rect(x, bounds.1, measure(value.len()) + 8, bounds.3),
            value,
            15,
            false,
            p.text,
            LEFT,
        );
        c.fill(Rect(x + caret, bounds.1 + 3, 1, bounds.3 - 6), p.text);
    } else if !value.is_empty() {
        c.text(
            bounds,
            value,
            15,
            false,
            if enabled { p.text } else { p.muted },
            LEFT,
        );
    }
    c.unclip(clip);
}
impl View {
    pub fn draw_files(&mut self, c: &Canvas, b: Rect) {
        let p = c.colors;
        let l = self.language;
        let clip = c.clip(b);
        let Rect(x, y, w, h) = b.inset(28, 28);
        let enabled = self.status.connected && !self.status.ending && self.viewer.files_allowed();
        let available = enabled && self.files.cancel.is_none();
        let ready = enabled && !self.viewer.view_only && self.files.ready();
        let selected = self.files.selected.len();
        let wbutton = |key, min| {
            c.measure(l.text(key), 14, false, 0)
                .0
                .saturating_add(32)
                .max(min)
        };
        let widths = [
            wbutton("OpenRemoteFolder", 64),
            wbutton("ParentFolder", 78),
            wbutton("Refresh", 92),
        ];
        let path = Rect(x, y + 29, w - widths.iter().sum::<i32>() - 36, 27);
        let focused = self.focus == Some(Action::File(FileAction::Path)) && available;
        c.text(
            Rect(x, y, w, 19),
            l.text("RemoteFolder"),
            14,
            false,
            p.muted,
            LEFT,
        );
        edit_box(
            c,
            path,
            &self.files.edit.value,
            l.text("RemoteFolderPlaceholder"),
            focused.then_some(&self.files.edit),
            available,
        );
        if available {
            self.areas.push((path, Action::File(FileAction::Path)));
        }
        let mut bx = x + path.2 + 12;
        let parent_ok = available && parent(&self.files.directory) != self.files.directory;
        for ((key, action, ok), width) in [
            ("OpenRemoteFolder", FileAction::Go, available),
            ("ParentFolder", FileAction::Parent, parent_ok),
            ("Refresh", FileAction::Refresh, available),
        ]
        .into_iter()
        .zip(widths)
        {
            self.button(
                c,
                Rect(bx, y + 23, width, 38),
                Action::File(action),
                key,
                "",
                false,
                ok,
            );
            bx += width + 12;
        }
        let mut bx = x;
        for (key, action, min) in [
            ("UploadFile", FileAction::Upload, 150),
            ("UploadFolder", FileAction::Folder, 160),
        ] {
            let width = wbutton(key, min);
            self.button(
                c,
                Rect(bx, y + 69, width, 38),
                Action::File(action),
                key,
                "",
                action == FileAction::Upload,
                ready,
            );
            bx += width + 12;
        }
        if selected > 1 {
            let value = l
                .text("DownloadItems")
                .replace("{0}", &selected.to_string());
            let bounds = Rect(
                bx,
                y + 69,
                (c.measure(&value, 16, false, 0).0 + 34).max(102),
                38,
            );
            let action = Action::File(FileAction::Download);
            if ready {
                self.areas.push((bounds, action));
            }
            c.round(
                bounds,
                6.,
                if self.pointer == Some(action) {
                    p.input
                } else {
                    p.surface
                },
                Some(p.border),
            );
            c.text(
                bounds,
                &value,
                16,
                false,
                if ready { p.text } else { p.muted },
                CENTER,
            );
        } else {
            self.button(
                c,
                Rect(bx, y + 69, wbutton("Download", 102), 38),
                Action::File(FileAction::Download),
                "Download",
                "",
                false,
                ready && selected == 1,
            );
        }
        let label = l.text("SelectedFile");
        let label_w = c.measure(label, 14, false, 0).0 + 12;
        c.text(
            Rect(x, y + 115, label_w, 27),
            label,
            14,
            false,
            p.muted,
            LEFT,
        );
        let selection = Rect(x + label_w, y + 115, w - label_w, 27);
        edit_box(
            c,
            selection,
            &self.files.selected_text(l),
            l.text("SelectFileInList"),
            None,
            true,
        );
        if selected > 0 {
            self.areas
                .push((selection, Action::File(FileAction::Selected)));
        }
        let state = if self.files.loading {
            l.text("Loading").to_owned()
        } else if self.files.error {
            l.text("CannotReadCheckPath").into()
        } else if !self.files.loaded {
            String::new()
        } else if self.files.rows.is_empty() {
            l.text("EmptyFolder").to_owned()
        } else {
            l.text("ItemCount")
                .replace("{0}", &self.files.rows.len().to_string())
        };
        c.text(Rect(x, y + 150, w, 20), &state, 14, false, p.muted, LEFT);
        let bottom = y + h;
        self.draw_file_table(
            c,
            Rect(x, y + 182, w, (h - 278).max(HEADER + ROW)),
            enabled && !self.files.loading,
        );
        let interrupted = self
            .files
            .cancel
            .as_ref()
            .is_some_and(|x| x.load(AtomicOrder::Acquire));
        self.button(
            c,
            Rect(x + w - 100, bottom - 80, 100, 38),
            Action::File(FileAction::Cancel),
            "Cancel",
            "",
            false,
            !self.files.loading && !interrupted && self.files.cancel.is_some(),
        );
        let t = &self.files.transfer;
        let label = if t.name.is_empty() {
            l.text("FileTransfers")
        } else {
            &t.name
        };
        c.text(
            Rect(x, bottom - 80, w - 112, 38),
            label,
            14,
            false,
            p.text,
            LEFT,
        );
        let bar = Rect(x, bottom - 38, w, 12);
        c.fill(bar, p.border);
        if t.verified || t.meter.is_some() {
            let percent = if t.verified || t.done >= t.total {
                100
            } else {
                t.meter
                    .as_ref()
                    .and_then(|v| v.snapshot().percent)
                    .unwrap_or_default()
            };
            c.fill(
                Rect(x, bar.1, w * percent as i32 / 100, 12),
                if p.dark { TEAL } else { 0x06b025 },
            );
        } else if let Some(start) = t.started {
            c.fill(
                Rect(
                    x + (w * 3 / 4) * (start.elapsed().as_millis() % 2000) as i32 / 2000,
                    bar.1,
                    w / 4,
                    12,
                ),
                TEAL,
            );
        }
        let details = t.details(l);
        c.text(
            Rect(x, bottom - 26, w, 26),
            if details.is_empty() {
                l.text("FileTransferReady")
            } else {
                &details
            },
            14,
            false,
            p.muted,
            LEFT,
        );
        c.unclip(clip);
    }

    fn draw_file_table(&mut self, c: &Canvas, b: Rect, enabled: bool) {
        let p = c.colors;
        let f = &mut self.files;
        let total = f.layout.width.iter().sum::<i32>();
        let maximum = (b.3 - HEADER) / ROW;
        let vertical = f.rows.len() as i32 > maximum;
        let horizontal = total > b.2 - if vertical { 17 } else { 0 };
        f.capacity = ((b.3 - HEADER - if horizontal { 17 } else { 0 }) / ROW).max(1) as usize;
        let vertical = f.rows.len() > f.capacity;
        let grid = Rect(
            b.0,
            b.1,
            b.2 - if vertical { 17 } else { 0 },
            b.3 - if horizontal { 17 } else { 0 },
        );
        f.grid = grid;
        f.first = f.first.min(f.rows.len().saturating_sub(f.capacity));
        f.horizontal = f.horizontal.clamp(0, (total - grid.2).max(0));
        c.fill(b, p.surface);
        let clip = c.clip(grid);
        c.fill(
            Rect(b.0, b.1, grid.2, HEADER),
            if p.dark { p.input } else { 0xf6f7fa },
        );
        let mut x = b.0 - f.horizontal;
        for (display, &column) in f.layout.order.iter().enumerate() {
            let w = f.layout.width[column];
            let mut caption = self.language.text(LABEL[column]).to_owned();
            if column == f.sort {
                caption.push_str(if f.descending { "  ▼" } else { "  ▲" });
            }
            let head = Rect(x, b.1, w, HEADER);
            let action = Action::File(FileAction::Column(column));
            if self.pointer == Some(action) {
                c.fill(head, p.selected);
            }
            if let Some(Drag::Reorder(from, _, to)) = f.drag
                && from != to
                && to == display
            {
                c.fill(Rect(x, b.1, w, 3), TEAL);
            }
            c.text(
                head.inset(6, 0),
                &caption,
                14,
                false,
                p.text,
                if column == 2 { RIGHT } else { LEFT },
            );
            c.fill(Rect(x + w - 1, b.1, 1, HEADER), p.border);
            let left = x.max(grid.0);
            let right = (x + w).min(grid.0 + grid.2);
            if enabled && right > left {
                self.areas
                    .push((Rect(left, b.1, right - left, HEADER), action));
            }
            x += w;
        }
        let mut y = b.1 + HEADER;
        for (i, r) in f.rows.iter().enumerate().skip(f.first).take(f.capacity) {
            let bounds = Rect(b.0, y, grid.2, ROW);
            let action = Action::File(FileAction::Row(i));
            let select = f.selected.contains(&i);
            if select || self.pointer == Some(action) {
                c.fill(
                    bounds,
                    if p.dark {
                        if select { 0x23536a } else { p.input }
                    } else if select {
                        0xcce8ff
                    } else {
                        0xe5f3ff
                    },
                );
            }
            if enabled {
                self.areas.push((bounds, action));
            }
            let mut x = b.0 - f.horizontal;
            let size = r
                .size
                .map(|v| format_size(self.language, v))
                .unwrap_or_else(|| "—".into());
            let modified = r.date.map(local_date).unwrap_or_else(|| "—".into());
            let values = [
                r.name.as_str(),
                self.language.text(if r.folder { "Folder" } else { "File" }),
                &size,
                &modified,
            ];
            for &column in &f.layout.order {
                let w = f.layout.width[column];
                c.text(
                    Rect(x + 6, y, w - 12, ROW),
                    values[column],
                    14,
                    false,
                    if enabled { p.text } else { p.muted },
                    if column == 2 { RIGHT } else { LEFT },
                );
                x += w;
            }
            y += ROW;
        }
        c.unclip(clip);
        f.vertical = Rect::default();
        f.across = Rect::default();
        if vertical {
            let track = Rect(grid.0 + grid.2, b.1, 17, grid.3);
            let ht = (track.3 * f.capacity as i32 / f.rows.len() as i32).max(22);
            let offset = (track.3 - ht) * f.first as i32 / (f.rows.len() - f.capacity) as i32;
            c.fill(track, p.input);
            f.vertical = Rect(track.0 + 3, b.1 + offset, 11, ht);
            c.round(f.vertical, 3., p.muted, None);
        }
        if horizontal {
            let track = Rect(b.0, b.1 + grid.3, grid.2, 17);
            let width = (grid.2 * grid.2 / total).max(22);
            let offset = (grid.2 - width) * f.horizontal / (total - grid.2).max(1);
            c.fill(track, p.input);
            f.across = Rect(track.0 + offset, track.1 + 3, width, 11);
            c.round(f.across, 3., p.muted, None);
        }
    }
}

impl Files {
    pub fn transferring(&self) -> bool {
        self.cancel.is_some() && !self.loading
    }
    fn divider(&self, x: i32, y: i32) -> Option<usize> {
        if !self.grid.contains(x, y) || y >= self.grid.1 + HEADER {
            return None;
        }
        let local = x - self.grid.0 + self.horizontal;
        self.layout
            .edges()
            .iter()
            .position(|v| (v - local).abs() <= 4)
            .map(|p| self.layout.order[p])
    }
}
impl App {
    pub fn file_open(&mut self) {
        if !self.view.files.restored {
            self.view.files.layout = Layout::normalized(
                &read_json(self.view.root.join("tables/remoteFiles.json")).unwrap_or_default(),
            );
            self.view.files.restored = true;
        }
        if !self.view.files.loaded || self.view.files.rows.is_empty() {
            self.file_action(FileAction::Refresh);
        }
    }
    fn may_browse(&self) -> bool {
        !self.isolated
            && !self.view.modal
            && self.view.status.connected
            && !self.view.status.ending
            && self.view.viewer.files_allowed()
            && self.playback.is_some()
    }
    fn open_path(&mut self, path: String) {
        if !self.may_browse() || self.view.files.cancel.is_some() {
            return;
        }
        let f = &mut self.view.files;
        f.directory = path.clone();
        f.edit.set(path.clone());
        f.loaded = false;
        f.selected.clear();
        f.first = 0;
        f.horizontal = 0;
        self.begin_file(Task::List(path));
    }
    pub fn file_action(&mut self, action: FileAction) {
        if action == FileAction::Cancel {
            self.view.files.stop();
            self.dirty = true;
            return;
        }
        if !self.may_browse() || self.view.files.loading {
            return;
        }
        let f = &mut self.view.files;
        self.view.focus = Some(Action::File(action));
        self.dirty = true;
        match action {
            FileAction::Row(i) => f.select(i, down(VK_CONTROL), down(VK_SHIFT)),
            FileAction::Column(i) if i < 4 => {
                f.descending = f.sort == i && !f.descending;
                f.sort = i;
                f.sort();
            }
            FileAction::Path if f.cancel.is_none() => {
                f.edit.anchor = 0;
                f.edit.caret = f.edit.value.len();
            }
            FileAction::Selected => (),
            FileAction::Refresh if f.cancel.is_none() => {
                let path = f.directory.clone();
                self.begin_file(Task::List(path));
            }
            FileAction::Go if f.cancel.is_none() => {
                let path = f.edit.value.trim().trim_matches('"').replace('/', "\\");
                self.open_path(path);
            }
            FileAction::Parent if f.cancel.is_none() => {
                let path = parent(&f.directory).to_owned();
                if path != f.directory {
                    self.open_path(path);
                }
            }
            FileAction::Upload | FileAction::Folder if f.ready() => {
                let destination = f.directory.clone();
                self.begin_file(Task::Upload(destination, action == FileAction::Folder));
            }
            FileAction::Download if f.ready() && !f.selected.is_empty() => {
                let entries = f
                    .selected
                    .iter()
                    .filter_map(|&i| f.rows.get(i).cloned())
                    .collect();
                self.begin_file(Task::Download(entries));
            }
            _ => (),
        }
    }

    pub fn file_key(&mut self, key: u16) -> bool {
        if self.view.page != Page::Files || !self.may_browse() {
            return false;
        }
        self.dirty = true;
        let ctrl = down(VK_CONTROL);
        let shift = down(VK_SHIFT);
        if key == VK_TAB {
            // A Windows list view is one tab stop. Navigate its rows with the
            // arrow keys instead of tabbing through every cell and header.
            let f = &self.view.files;
            let first = f.first.min(f.rows.len().saturating_sub(1));
            let last = (first + f.capacity.max(1) - 1).min(f.rows.len().saturating_sub(1));
            let cursor = f.cursor.clamp(first, last);
            let action = |a| match a {
                Action::File(FileAction::Column(_)) => None,
                Action::File(FileAction::Row(i)) if i != cursor => None,
                other => Some(other),
            };
            let stops: Vec<_> = self
                .view
                .areas
                .iter()
                .filter_map(|&(_, a)| action(a))
                .collect();
            if !stops.is_empty() {
                let focus = match self.view.focus {
                    Some(Action::File(FileAction::Column(_) | FileAction::Row(_))) => {
                        Some(Action::File(FileAction::Row(cursor)))
                    }
                    other => other,
                };
                let at = stops.iter().position(|&a| Some(a) == focus);
                self.view.focus = Some(
                    stops[match (at, shift) {
                        (Some(i), true) => (i + stops.len() - 1) % stops.len(),
                        (Some(i), false) => (i + 1) % stops.len(),
                        (None, true) => stops.len() - 1,
                        (None, false) => 0,
                    }],
                );
            }
            return true;
        }
        if key == VK_F5 {
            self.file_action(FileAction::Refresh);
            return true;
        }
        if key == VK_ESCAPE && self.view.files.transferring() {
            self.file_action(FileAction::Cancel);
            return true;
        }
        match self.view.focus {
            Some(Action::File(FileAction::Path)) if self.view.files.cancel.is_none() => {
                match key {
                    VK_RETURN => self.file_action(FileAction::Go),
                    VK_ESCAPE => {
                        self.view.files.edit.set(self.view.files.directory.clone());
                        self.view.focus = None;
                    }
                    _ => return self.view.files.edit.key(key, ctrl, shift, self.hwnd),
                }
                return true;
            }
            Some(Action::File(FileAction::Selected)) if ctrl && key == VK_C => {
                let _ = clipboard::write_text(
                    self.hwnd,
                    &self.view.files.selected_text(self.view.language),
                );
                return true;
            }
            Some(Action::File(FileAction::Row(_))) | None => (),
            _ => return false,
        }
        let f = &mut self.view.files;
        if f.loading {
            return false;
        }
        if key == VK_BACK {
            self.file_action(FileAction::Parent);
            return true;
        }
        if f.rows.is_empty() {
            return false;
        }
        let end = f.rows.len() - 1;
        let page = f.capacity.max(1);
        let next = match key {
            VK_HOME => 0,
            VK_END => end,
            VK_UP => f.cursor.saturating_sub(1),
            VK_DOWN => {
                if f.selected.is_empty() {
                    0
                } else {
                    (f.cursor + 1).min(end)
                }
            }
            VK_PRIOR => f.cursor.saturating_sub(page),
            VK_NEXT => (f.cursor + page).min(end),
            VK_SPACE => {
                f.select(f.cursor, ctrl, shift);
                return true;
            }
            VK_A if ctrl => {
                f.selected = (0..=end).collect();
                return true;
            }
            VK_C if ctrl => {
                let text = f
                    .selected
                    .iter()
                    .map(|&i| f.rows[i].path.as_str())
                    .collect::<Vec<_>>()
                    .join("\r\n");
                if !text.is_empty() {
                    let _ = clipboard::write_text(self.hwnd, &text);
                }
                return true;
            }
            VK_RETURN => {
                if f.selected.len() == 1
                    && f.selected.contains(&f.cursor)
                    && let Some(entry) = f.rows.get(f.cursor)
                    && entry.folder
                {
                    let path = entry.path.clone();
                    self.open_path(path);
                }
                return true;
            }
            _ => return false,
        };
        if ctrl && !shift {
            f.cursor = next;
            f.reveal();
        } else {
            f.select(next, ctrl, shift);
        }
        self.view.focus = Some(Action::File(FileAction::Row(next)));
        true
    }
    pub fn file_char(&mut self, unit: u16) -> bool {
        if self.view.page != Page::Files
            || !self.may_browse()
            || self.view.focus != Some(Action::File(FileAction::Path))
            || self.view.files.cancel.is_some()
        {
            return false;
        }
        self.view.files.edit.input(unit);
        self.dirty = true;
        true
    }
    pub fn file_scroll(&mut self, delta: i32) {
        let f = &mut self.view.files;
        f.first = (f.first as i32 - delta * 3)
            .clamp(0, f.rows.len().saturating_sub(f.capacity) as i32) as usize;
        self.dirty = true;
    }
    pub fn file_mouse_down(&mut self, x: i32, y: i32) -> bool {
        if self.view.page != Page::Files || !self.may_browse() {
            return false;
        }
        if let Some(Action::File(FileAction::Row(row))) = self.view.hit(x, y)
            && self.allow_drop()
        {
            // Let the normal press/release path handle an ordinary click.
            self.view.files.drag = Some(Drag::Export(row, x, y));
            return false;
        }
        let f = &mut self.view.files;
        let b = f.grid;
        f.drag = if let Some(col) = f.divider(x, y) {
            Some(Drag::Resize(col, x, f.layout.width[col]))
        } else if b.contains(x, y)
            && y < b.1 + HEADER
            && x - b.0 + f.horizontal < f.layout.width.iter().sum::<i32>()
        {
            let at = f.layout.position(x - b.0 + f.horizontal);
            Some(Drag::Reorder(at, x, at))
        } else if f.vertical.3 > 0 && Rect(b.0 + b.2, b.1, 17, b.3).contains(x, y) {
            if !f.vertical.contains(x, y) {
                f.first = (f.first as i32
                    + if y < f.vertical.1 {
                        -(f.capacity as i32)
                    } else {
                        f.capacity as i32
                    })
                .clamp(0, f.rows.len().saturating_sub(f.capacity) as i32)
                    as usize;
            }
            Some(Drag::Scroll(true, y, f.first as i32))
        } else if f.across.2 > 0 && Rect(b.0, b.1 + b.3, b.2, 17).contains(x, y) {
            if !f.across.contains(x, y) {
                f.horizontal = (f.horizontal + if x < f.across.0 { -b.2 } else { b.2 })
                    .clamp(0, (f.layout.width.iter().sum::<i32>() - b.2).max(0));
            }
            Some(Drag::Scroll(false, x, f.horizontal))
        } else {
            None
        };
        if f.drag.is_none() {
            return false;
        }
        self.view.pressed = None;
        self.dirty = true;
        unsafe {
            SetCapture(self.hwnd);
        }
        true
    }
    pub fn file_mouse_move(&mut self, x: i32, y: i32) -> bool {
        let f = &mut self.view.files;
        match f.drag {
            Some(Drag::Export(i, dx, dy)) => {
                if self.view.pressed != Some(Action::File(FileAction::Row(i))) || !down(VK_LBUTTON)
                {
                    f.drag = None;
                    return false;
                }
                if (dx - x).abs() < 5 && (dy - y).abs() < 5 {
                    return false;
                }
                f.drag = None;
                if !f.selected.contains(&i) {
                    f.select(i, down(VK_CONTROL), down(VK_SHIFT));
                }
                let rows = f
                    .selected
                    .iter()
                    .filter_map(|&j| f.rows.get(j).cloned())
                    .collect();
                self.view.pressed = None;
                unsafe {
                    ReleaseCapture();
                }
                self.export_files(virtual_drop::Selection::Rows(rows));
                return true;
            }
            Some(Drag::Resize(col, at, w)) => f.layout.width[col] = (w + x - at).clamp(32, 4000),
            Some(Drag::Reorder(from, at, _)) => {
                let to = if (x - at).abs() >= 5 {
                    f.layout.position(x - f.grid.0 + f.horizontal)
                } else {
                    from
                };
                f.drag = Some(Drag::Reorder(from, at, to));
            }
            Some(Drag::Scroll(true, at, start)) => {
                let max = f.rows.len().saturating_sub(f.capacity) as i32;
                f.first = (start + (y - at) * max / (f.grid.3 - f.vertical.3).max(1)).clamp(0, max)
                    as usize;
            }
            Some(Drag::Scroll(false, at, start)) => {
                let max = (f.layout.width.iter().sum::<i32>() - f.grid.2).max(0);
                f.horizontal =
                    (start + (x - at) * max / (f.grid.2 - f.across.2).max(1)).clamp(0, max);
            }
            None => return false,
        }
        self.dirty = true;
        true
    }
    pub fn file_mouse_up(&mut self) -> bool {
        let f = &mut self.view.files;
        let Some(drag) = f.drag.take() else {
            return false;
        };
        if matches!(drag, Drag::Export(..)) {
            return false;
        }
        unsafe {
            ReleaseCapture();
        }
        self.dirty = true;
        match drag {
            Drag::Scroll(..) | Drag::Export(..) => return true,
            Drag::Reorder(from, _, to) if from == to => {
                let col = f.layout.order[from];
                self.file_action(FileAction::Column(col));
                return true;
            }
            Drag::Reorder(from, _, to) => {
                if from < to {
                    f.layout.order[from..=to].rotate_left(1);
                } else {
                    f.layout.order[to..=from].rotate_right(1);
                }
            }
            Drag::Resize(..) => (),
        }
        if !self.isolated {
            f.layout.save(&self.view.root);
        }
        true
    }
    pub fn file_double_click(&mut self, x: i32, y: i32) -> bool {
        if self.view.page != Page::Files || !self.may_browse() {
            return false;
        }
        if let Some(col) = self.view.files.divider(x, y) {
            let f = &mut self.view.files;
            let max = f
                .rows
                .iter()
                .map(|r| match col {
                    0 => r.name.encode_utf16().count(),
                    1 => self
                        .view
                        .language
                        .text(if r.folder { "Folder" } else { "File" })
                        .len(),
                    2 => r
                        .size
                        .map_or(1, |s| format_size(self.view.language, s).len()),
                    _ => 22,
                })
                .max()
                .unwrap_or(0);
            f.layout.width[col] =
                ((max.max(self.view.language.text(LABEL[col]).len() + 3) * 9 + 20) as i32)
                    .clamp(32, 4000);
            if !self.isolated {
                f.layout.save(&self.view.root);
            }
            self.dirty = true;
            return true;
        }
        if let Some(Action::File(FileAction::Row(i))) = self.view.hit(x, y)
            && self.view.files.selected.len() == 1
            && self.view.files.selected.contains(&i)
            && let Some(row) = self.view.files.rows.get(i)
            && row.folder
        {
            self.open_path(row.path.clone());
            return true;
        }
        false
    }
}

// The modal pickers run on a separate STA. The workspace keeps processing
// heartbeats, session ends and desktop changes while a dialog is open.
#[derive(Clone)]
struct Worker {
    hwnd: isize,
    language: Language,
    session: Session,
    operation: u64,
    generation: i64,
    tx: Sender<Event>,
    cancel: Arc<AtomicBool>,
}
impl App {
    fn begin_file(&mut self, task: Task) {
        if !task.allowed(self.view_only || self.view.viewer.view_only)
            || !self.may_browse()
            || self.view.files.cancel.is_some()
        {
            return;
        }
        let Some(playback) = &self.playback else {
            return;
        };
        let session = match &self.view.files.scope {
            Some(scope) => scope.clone(),
            None => {
                let Ok(scope) = playback.session.bind_files() else {
                    return;
                };
                scope
            }
        };
        if session.desktop_generation().ok() != Some(self.view.viewer.desktop) {
            self.view.files.reset();
            self.dirty = true;
            return;
        }
        let f = &mut self.view.files;
        f.scope = Some(session.clone());
        f.operation = f.operation.wrapping_add(1);
        let operation = f.operation;
        let cancel = Arc::new(AtomicBool::new(false));
        f.cancel = Some(cancel.clone());
        f.loading = matches!(task, Task::List(_));
        if !f.loading {
            f.transfer = Transfer {
                // The copy journal covers uploads and Explorer drags.
                journal_copy: matches!(task, Task::Upload(..) | Task::Drop(_) | Task::Export(..)),
                details: self.view.language.text("PreparingFileTransfer").to_owned(),
                started: Some(Instant::now()),
                ..Default::default()
            };
        }
        let worker = Worker {
            hwnd: self.hwnd as isize,
            language: self.view.language,
            session,
            operation,
            generation: self.local.generation,
            tx: self.tx.clone(),
            cancel,
        };
        if let Err(error) = thread::Builder::new()
            .name("RD files".into())
            .spawn(move || {
                let reply = worker.run(task);
                worker.send(reply);
            })
        {
            self.file_reply(FileResult {
                operation,
                result: Err(error),
            });
        }
        self.dirty = true;
    }
    pub fn file_reply(&mut self, reply: FileResult) {
        let f = &mut self.view.files;
        if f.operation != reply.operation || f.cancel.is_none() {
            return;
        }
        if self.view.status.ending
            || !self.view.status.connected
            || !self.view.viewer.files_allowed()
            || self.playback.is_none()
            || f.scope.as_ref().and_then(|s| s.desktop_generation().ok())
                != Some(self.view.viewer.desktop)
        {
            f.reset();
            return;
        }
        self.dirty = true;
        if let Ok(Reply::DragReady(names, ack)) = reply.result {
            self.arm_export(names, ack);
            return;
        }
        if f.drops.viewer_pending {
            f.drops.viewer_pending = false;
            // A non-file drag may still be moving inside the viewer.
            if !matches!(&reply.result, Ok(Reply::Dismissed)) || !down(VK_LBUTTON) {
                self.release_keys();
            }
        }
        let f = &mut self.view.files;
        let loading = f.loading;
        let dropped = !loading && f.drops.busy();
        let dismissed = matches!(reply.result, Ok(Reply::Dismissed));
        let placement_warning = matches!(reply.result, Ok(Reply::Uploaded(Some(_))));
        if !loading
            && f.transfer.journal_copy
            && !f
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(AtomicOrder::Acquire))
        {
            match &reply.result {
                Ok(Reply::DragEnd(skipped)) if !skipped.is_empty() => {
                    self.report_event("file_copy_finished_with_skips", None);
                }
                Ok(Reply::DragEnd(_) | Reply::Uploaded(_)) => {
                    self.report_event("file_copy_verified", None);
                    if let Ok(Reply::Uploaded(Some(error))) = &reply.result {
                        self.report_event("desktop_position_failed", Some(error));
                    }
                }
                Err(error) => self.report_event("file_transfer_failed", Some(error)),
                _ => {}
            }
        }
        let f = &mut self.view.files;
        let refresh = match reply.result {
            Ok(Reply::DragReady(..)) => unreachable!(),
            Ok(Reply::DragEnd(skipped)) => {
                f.drops.skipped(&skipped);
                f.transfer.started = None;
                f.transfer.meter = None;
                f.transfer.verified = skipped.is_empty();
                f.transfer.details = if skipped.is_empty() {
                    self.view.language.text("DownloadVerified").to_owned()
                } else {
                    self.view
                        .language
                        .text("TransferSkippedFiles")
                        .replace("{0}", &skipped.len().to_string())
                };
                false
            }
            Ok(Reply::DropResolved(directory, position)) => {
                f.drops.resolved(directory, position);
                return;
            }
            Ok(Reply::DropList(names)) => {
                f.drops.listed(names);
                return;
            }
            Ok(Reply::DropItem(i, verified)) => {
                f.drops.item(i, verified);
                return;
            }
            Ok(Reply::Progress(name, m)) => {
                let t = &mut f.transfer;
                if t.name != name {
                    t.meter = None;
                }
                t.name = name;
                t.done = m.transferred;
                t.total = m.total;
                t.meter
                    .get_or_insert_with(|| Tracker::new(Default::default()))
                    .report("transferring", t.done, t.total);
                return;
            }
            Ok(Reply::Listed(dir, rows)) => {
                f.listed(dir, rows);
                if matches!(self.view.focus, Some(Action::File(FileAction::Row(_)))) {
                    self.view.focus =
                        (!f.rows.is_empty()).then_some(Action::File(FileAction::Row(f.cursor)));
                }
                false
            }
            Ok(Reply::Dismissed) => {
                f.transfer = Transfer::default();
                false
            }
            Ok(verified @ (Reply::Downloaded | Reply::Uploaded(_))) => {
                let t = &mut f.transfer;
                t.meter = None;
                t.started = None;
                t.verified = true;
                let language = self.view.language;
                t.details = match verified {
                    Reply::Downloaded => language.text("DownloadVerified").into(),
                    Reply::Uploaded(Some(error)) => {
                        format!("{} — {error}", language.text("UploadVerified"))
                    }
                    _ => language.text("UploadVerified").into(),
                };
                true
            }
            Err(error) if loading => {
                f.error = true;
                f.loaded = false;
                f.rows.clear();
                f.selected.clear();
                f.cursor = 0;
                f.anchor = 0;
                self.view.status.message = error.to_string();
                false
            }
            Err(error) => {
                let t = &mut f.transfer;
                t.details = if error.kind() == io::ErrorKind::Interrupted {
                    self.view
                        .language
                        .text(if f.drops.exporting {
                            "DragAgainToResume"
                        } else {
                            "TransferPaused"
                        })
                        .into()
                } else {
                    error.to_string()
                };
                t.meter = None;
                t.started = None;
                false
            }
        };
        f.loading = false;
        f.cancel = None;
        if placement_warning {
            f.drops.placement_warning(&f.transfer.details);
        } else if dropped {
            f.drops.finish(
                refresh || dismissed || f.transfer.verified,
                &f.transfer.details,
            );
        }
        if refresh {
            // A transfer can finish while the user is in the viewer or settings.
            // Do not steal focus or leave an invisible button bound to Enter.
            f.loaded = false;
            if self.view.page == Page::Files && !self.view.modal {
                let path = f.directory.clone();
                self.begin_file(Task::List(path));
            }
        }
    }
}

fn absolute(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}
fn valid_part(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with(['.', ' '])
        || part
            .chars()
            .any(|c| c.is_control() || "<>:\"|?*/\\".contains(c))
    {
        return false;
    }
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem[3..].chars().count() == 1
        && stem[3..].chars().next().is_some_and(|c| c.is_numeric()))
}
fn relative(value: &str) -> io::Result<String> {
    if value.encode_utf16().count() > 259 || !value.split(['/', '\\']).all(valid_part) {
        return Err(invalid());
    }
    Ok(value.replace('/', "\\"))
}
fn directory_path(workspace: &str, requested: &str) -> io::Result<String> {
    let requested = requested.replace('/', "\\");
    let path = if absolute(&requested) {
        PathBuf::from(&requested)
    } else {
        if requested.starts_with('\\') || requested.contains(':') {
            return Err(invalid());
        }
        Path::new(workspace).join(&requested)
    };
    let s = text(&path)?;
    if !absolute(s)
        || s[3..]
            .split('\\')
            .filter(|v| !v.is_empty())
            .any(|v| !valid_part(v))
    {
        return Err(invalid());
    }
    let mut resolved = path.components().collect::<PathBuf>();
    if resolved.as_os_str().is_empty() {
        resolved = path;
    }
    Ok(text(&resolved)?.into())
}
fn listing(dir: &str, raw: &Value) -> io::Result<Vec<Entry>> {
    let rows = raw
        .as_array()
        .filter(|r| r.len() <= 1000)
        .ok_or_else(invalid)?;
    let mut seen = HashSet::new();
    let mut entries = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let name = row["name"]
            .as_str()
            .filter(|s| valid_part(s))
            .ok_or_else(invalid)?;
        let path = row["path"].as_str().ok_or_else(invalid)?;
        let expected = Path::new(dir).join(name);
        if path.to_uppercase() != text(&expected)?.to_uppercase()
            || !seen.insert(path.to_uppercase())
        {
            return Err(invalid());
        }
        let folder = row["directory"].as_bool().ok_or_else(invalid)?;
        let date = row["modifiedUtc"]
            .as_str()
            .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok());
        entries.push(Entry {
            name: name.into(),
            path: path.into(),
            folder,
            size: row["size"].as_u64(),
            date,
            index,
        });
    }
    Ok(entries)
}
struct Apartment;
impl Apartment {
    fn open() -> io::Result<Self> {
        let result = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        if result < 0 {
            Err(io::Error::from_raw_os_error(result))
        } else {
            Ok(Self)
        }
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

fn selected_paths(buffer: &[u16]) -> io::Result<Vec<PathBuf>> {
    let mut parts = buffer
        .split(|u| *u == 0)
        .take_while(|p| !p.is_empty())
        .map(|s| PathBuf::from(OsString::from_wide(s)));
    let first = parts.next().ok_or_else(invalid)?;
    if !absolute(text(&first)?) {
        return Err(invalid());
    }
    let mut paths = Vec::new();
    for path in parts {
        if !valid_part(text(&path)?) || paths.len() >= LIMIT {
            return Err(invalid());
        }
        paths.push(first.join(path));
    }
    if paths.is_empty() {
        paths.push(first);
    }
    Ok(paths)
}

impl Worker {
    fn send(&self, result: io::Result<Reply>) {
        if self
            .tx
            .send(Event::File(
                self.generation,
                FileResult {
                    operation: self.operation,
                    result,
                },
            ))
            .is_err()
        {
            self.cancel.store(true, AtomicOrder::Release);
        }
    }
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(AtomicOrder::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.session.desktop_generation().map(drop)
    }
    fn run(&self, task: Task) -> io::Result<Reply> {
        self.check()?;
        if let Task::List(path) = task {
            let workspace = if absolute(&path) {
                String::new()
            } else {
                self.session.status()?["workspace"]
                    .as_str()
                    .ok_or_else(invalid)?
                    .to_string()
            };
            let directory = directory_path(&workspace, &path)?;
            self.check()?;
            let reply = self.session.list_files(&path)?;
            self.check()?;
            let rows = listing(&directory, &reply)?;
            return Ok(Reply::Listed(directory, rows));
        }
        let _apartment = Apartment::open()?;
        match task {
            Task::Export(selection, cache) => self.export(selection, cache),
            Task::Drop(batch) => self.transfer_drop(batch),
            Task::Upload(remote, folder) => {
                let paths = if folder {
                    self.pick_folder()?.map(|d| vec![d])
                } else {
                    self.pick_files(None)?
                };
                let Some(paths) = paths else {
                    return Ok(Reply::Dismissed);
                };
                self.check()?;
                self.upload(paths, &remote, false)?;
                Ok(Reply::Uploaded(None))
            }
            Task::Download(rows) => {
                if let [file] = rows.as_slice()
                    && !file.folder
                {
                    let Some(paths) = self.pick_files(Some(&file.name))? else {
                        return Ok(Reply::Dismissed);
                    };
                    self.check()?;
                    let [path] = paths.as_slice() else {
                        return Err(invalid());
                    };
                    let overwrite = match local_item(path)? {
                        Some(true) => return Err(invalid()),
                        Some(false) => {
                            let name = text(path.file_name().map(Path::new).ok_or_else(invalid)?)?
                                .to_string();
                            self.confirm(text(path.parent().ok_or_else(invalid)?)?, &[name])?;
                            true
                        }
                        None => false,
                    };
                    self.check()?;
                    let mut last = None::<Instant>;
                    self.session
                        .download(&file.path, path, overwrite, &self.cancel, |m| {
                            if m.transferred == m.total
                                || last.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
                            {
                                last = Some(Instant::now());
                                self.send(Ok(Reply::Progress(file.name.clone(), m)));
                            }
                        })?;
                } else {
                    let Some(directory) = self.pick_folder()? else {
                        return Ok(Reply::Dismissed);
                    };
                    self.check()?;
                    self.download(&rows, &directory)?;
                }
                Ok(Reply::Downloaded)
            }
            Task::List(_) => unreachable!(),
        }
    }
    fn pick_files(&self, save: Option<&str>) -> io::Result<Option<Vec<PathBuf>>> {
        let mut buffer = vec![0u16; 65536];
        if let Some(name) = save {
            let initial = wide(name);
            if !valid_part(name) || initial.len() >= buffer.len() {
                return Err(invalid());
            }
            buffer[..initial.len()].copy_from_slice(&initial);
        }
        let options = if save.is_some() {
            0
        } else {
            OFN_ALLOWMULTISELECT | OFN_FILEMUSTEXIST
        };
        let mut open = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.hwnd as HWND,
            lpstrFile: buffer.as_mut_ptr(),
            nMaxFile: buffer.len() as u32,
            Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_HIDEREADONLY | OFN_PATHMUSTEXIST | options,
            ..Default::default()
        };
        // Replacements are explicitly confirmed against the resolved target
        // below, including batch conflict names, before any file is opened.
        let result = unsafe {
            if save.is_some() {
                GetSaveFileNameW(&mut open)
            } else {
                GetOpenFileNameW(&mut open)
            }
        };
        if result == 0 {
            let e = unsafe { CommDlgExtendedError() };
            return if e == 0 {
                Ok(None)
            } else {
                Err(io::Error::from_raw_os_error(e as i32))
            };
        }
        if save.is_some()
            && let Some(n) = buffer.iter().position(|&x| x == 0)
        {
            buffer.truncate(n + 1);
        }
        selected_paths(&buffer).map(Some)
    }
    fn pick_folder(&self) -> io::Result<Option<PathBuf>> {
        let mut display = [0u16; 260];
        let info = BROWSEINFOW {
            hwndOwner: self.hwnd as HWND,
            pszDisplayName: display.as_mut_ptr(),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX,
            ..Default::default()
        };
        unsafe {
            let id = SHBrowseForFolderW(&info);
            if id.is_null() {
                return Ok(None);
            }
            let mut out = vec![0u16; 32768];
            let ok = SHGetPathFromIDListEx(id, out.as_mut_ptr(), out.len() as u32, GPFIDL_DEFAULT);
            CoTaskMemFree(id.cast());
            if ok == 0 {
                return Err(invalid());
            }
            let n = out.iter().position(|&u| u == 0).ok_or_else(invalid)?;
            let dir = PathBuf::from(OsString::from_wide(&out[..n]));
            if local_item(&dir)? != Some(true) {
                return Err(invalid());
            }
            Ok(Some(dir))
        }
    }
    fn confirm(&self, directory: &str, files: &[String]) -> io::Result<()> {
        self.check()?;
        if files.is_empty() {
            return Ok(());
        }
        let mut message = self
            .language
            .text("ConfirmReplaceFiles")
            .replace("{0}", &files.len().to_string())
            .replace("{1}", directory);
        message.push('\n');
        for filename in files.iter().take(8) {
            message.push('\n');
            message.push_str(filename);
        }
        let response = unsafe {
            MessageBoxW(
                self.hwnd as HWND,
                wide(&message).as_ptr(),
                wide(self.language.text("FileTransfers")).as_ptr(),
                MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        if response != IDOK {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.check()
    }
}

/// Refuse any link/junction along the selected tree. The controller also
/// validates file handles and integrity at commit, after conflict approval.
fn local_item(path: &Path) -> io::Result<Option<bool>> {
    if !absolute(text(path)?) {
        return Err(invalid());
    }
    let mut folder = None;
    // Reject a parent junction before following it to inspect a child.
    for (i, p) in path
        .ancestors()
        .enumerate()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        match fs::symlink_metadata(p) {
            Ok(m)
                if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                    || (i > 0 && !m.is_dir()) =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Cannot copy links or junctions.",
                ));
            }
            Ok(m) if i == 0 => folder = Some(m.is_dir()),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(folder)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    source_path: String,
    relative_path: String,
    directory: bool,
    size: u64,
    #[serde(default)]
    modified_utc: Option<String>,
}
fn approved_paths(rows: &[Entry], entries: &[Value]) -> io::Result<Vec<Item>> {
    if rows.is_empty() || entries.len() > LIMIT || entries.is_empty() {
        return Err(invalid());
    }
    let mut names = HashSet::new();
    let mut result = Vec::with_capacity(entries.len());
    for data in entries {
        let mut item: Item = serde_json::from_value(data.clone())?;
        item.relative_path = relative(&item.relative_path)?;
        let name = item.relative_path.split('\\').next().ok_or_else(invalid)?;
        let top = rows
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
            .ok_or_else(invalid)?;
        let expected = Path::new(&top.path)
            .parent()
            .ok_or_else(invalid)?
            .join(&item.relative_path);
        if !names.insert(item.relative_path.to_uppercase())
            || !absolute(&item.source_path)
            || text(&expected)?.to_uppercase() != item.source_path.to_uppercase()
            || (item.relative_path == name && item.directory != top.folder)
            || (item.relative_path != name && !top.folder)
            || (item.directory && item.size != 0)
            || item.size > 16u64 << 30
        {
            return Err(invalid());
        }
        result.push(item);
    }
    if rows.iter().any(|r| !names.contains(&r.name.to_uppercase())) {
        return Err(invalid());
    }
    Ok(result)
}
fn local_manifest(paths: Vec<PathBuf>, cancel: &AtomicBool) -> io::Result<Vec<Value>> {
    let mut todo = Vec::new();
    for path in paths.into_iter().rev() {
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(invalid)?
            .to_string();
        todo.push((path, name));
    }
    let mut names = HashSet::new();
    let mut items = Vec::new();
    while let Some((path, name)) = todo.pop() {
        if cancel.load(AtomicOrder::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let relative = relative(&name)?;
        if items.len() >= LIMIT || !names.insert(relative.to_uppercase()) {
            return Err(invalid());
        }
        let directory = local_item(&path)?.ok_or(io::ErrorKind::NotFound)?;
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || directory != meta.is_dir()
        {
            return Err(invalid());
        }
        let size = if directory { 0 } else { meta.len() };
        if size > 16u64 << 30 {
            return Err(invalid());
        }
        let modified = OffsetDateTime::from(meta.modified()?)
            .format(&Rfc3339)
            .map_err(io::Error::other)?;
        items.push(
            json!({"sourcePath":text(&path)?,"relativePath":relative,"size":size,
            "directory":directory,"modifiedUtc":modified}),
        );
        if directory {
            let mut children = Vec::new();
            for entry in fs::read_dir(path)? {
                if cancel.load(AtomicOrder::Acquire) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if items.len() + children.len() + todo.len() >= LIMIT {
                    return Err(invalid());
                }
                let entry = entry?;
                let key = entry.file_name().into_string().map_err(|_| invalid())?;
                children.push((entry.path(), format!("{relative}\\{key}")));
            }
            children.sort_by_cached_key(|v| v.1.to_uppercase());
            todo.extend(children.into_iter().rev());
        }
    }
    if items.is_empty() {
        return Err(invalid());
    }
    Ok(items)
}
impl Worker {
    fn progress<'a>(
        &'a self,
        name: &'a str,
        done: u64,
        total: u64,
    ) -> impl FnMut(TransferProgress) + 'a {
        let mut last = None::<Instant>;
        move |m| {
            if m.transferred == m.total
                || last.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
            {
                last = Some(Instant::now());
                self.send(Ok(Reply::Progress(
                    name.into(),
                    TransferProgress {
                        transferred: done + m.transferred,
                        total,
                    },
                )));
            }
        }
    }
    fn upload(&self, local: Vec<PathBuf>, target: &str, dropped: bool) -> io::Result<()> {
        let entries = local_manifest(local, &self.cancel)?;
        self.check()?;
        if dropped {
            let names = entries
                .iter()
                .filter(|e| e["directory"] == false)
                .filter_map(|e| e["relativePath"].as_str().map(str::to_owned))
                .collect();
            self.send(Ok(Reply::DropList(names)));
        }
        let conflicts: Vec<String> =
            serde_json::from_value(self.session.file_conflicts(target, &entries)?)?;
        self.confirm(target, &conflicts)?;
        let approved: HashSet<_> = conflicts.iter().map(|p| p.to_uppercase()).collect();
        self.check()?;
        self.session.create_directories(target, &entries)?;
        let total = entries.iter().filter_map(|e| e["size"].as_u64()).sum();
        let mut done = 0;
        let mut index = 0;
        for data in entries {
            self.check()?;
            let item: Item = serde_json::from_value(data)?;
            if item.directory {
                continue;
            }
            let name = &item.relative_path;
            let source = Path::new(&item.source_path);
            let dest = Path::new(target).join(name);
            if local_item(source)? != Some(false) || fs::metadata(source)?.len() != item.size {
                return Err(invalid());
            }
            if dropped {
                self.send(Ok(Reply::DropItem(index, false)));
            }
            let verified = self.session.upload(
                source,
                text(&dest)?,
                approved.contains(&name.to_uppercase()),
                &self.cancel,
                self.progress(name, done, total),
            )?;
            if verified.size != item.size {
                return Err(invalid());
            }
            if dropped {
                self.send(Ok(Reply::DropItem(index, true)));
            }
            index += 1;
            done += verified.size;
        }
        self.check()
    }
    fn manifest(&self, rows: &[Entry]) -> io::Result<Vec<Item>> {
        let mut items = Vec::new();
        for group in rows.chunks(256) {
            self.check()?;
            let names = group.iter().map(|r| r.path.clone()).collect::<Vec<_>>();
            let reply = self.session.file_manifest(&names)?;
            let chunk = approved_paths(group, reply.as_array().ok_or_else(invalid)?)?;
            if items.len() + chunk.len() > LIMIT {
                return Err(invalid());
            }
            items.extend(chunk);
        }
        Ok(items)
    }
    fn download(&self, rows: &[Entry], directory: &Path) -> io::Result<()> {
        let items = self.manifest(rows)?;
        let mut conflicts = Vec::new();
        for item in &items {
            self.check()?;
            if let Some(folder) = local_item(&directory.join(&item.relative_path))? {
                if folder != item.directory {
                    return Err(invalid());
                }
                if !folder {
                    conflicts.push(item.relative_path.clone());
                }
            }
        }
        self.confirm(text(directory)?, &conflicts)?;
        let approved: HashSet<_> = conflicts.into_iter().collect();
        let total = items.iter().map(|e| e.size).sum();
        let mut done = 0;
        for item in items {
            self.check()?;
            let name = &item.relative_path;
            let target = directory.join(name);
            if item.directory {
                match local_item(&target)? {
                    Some(false) => return Err(invalid()),
                    Some(true) => (),
                    None => fs::create_dir(&target)?,
                }
            } else {
                let verified = self.session.download(
                    &item.source_path,
                    &target,
                    approved.contains(name),
                    &self.cancel,
                    self.progress(name, done, total),
                )?;
                if verified.size != item.size {
                    return Err(invalid());
                }
                done += verified.size;
            }
        }
        self.check()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn view_only_allows_directory_reads_but_no_transfers() {
        assert!(Task::List(String::new()).allowed(true));
        for task in [
            Task::Upload(String::new(), true),
            Task::Upload(String::new(), false),
            Task::Download(Vec::new()),
        ] {
            assert!(!task.allowed(true));
            assert!(task.allowed(false));
        }
    }
    fn sample() -> Vec<Entry> {
        listing(
            r"C:\work",
            &json!([
                {"name":"d","directory":true,"path":r"C:\work\d","size":null},
                {"name":"b","directory":false,"path":r"C:\work\b","size":10},
                {"name":"a","directory":false,"path":r"C:\work\a","size":2},
                {"name":"c","directory":false,"path":r"C:\work\c","size":10}
            ]),
        )
        .unwrap()
    }

    #[test]
    fn sorting_selection_and_completed_column_gestures_match_windows_layout() {
        let mut f = Files::default();
        f.capacity = 2;
        f.listed(r"C:\work".into(), sample());
        assert_eq!(f.rows[0].name, "a");
        f.select(1, false, false);
        f.select(2, false, true);
        assert_eq!(f.selected.len(), 2);
        f.sort = 2;
        f.descending = true;
        f.sort();
        assert_eq!(
            f.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["b", "c", "a", "d"]
        );
        assert_eq!(f.selected, BTreeSet::from([0, 1]));
        f.select(0, true, false);
        assert_eq!(f.selected_text(Language::English), r"C:\work\c");
        f.listed(r"C:\work".into(), sample());
        assert_eq!(f.selected_text(Language::English), r"C:\work\c");
        f.edit.set(r"C:\other".into());
        assert!(!f.ready());
        let layout = Layout::normalized(&json!([
            {"Id":"modified","Order":0,"Width":199},
            {"Id":"size","Order":1,"Width":12},
            {"Id":"size","Order":2,"Width":123},
            {"Id":"unknown","Order":3,"Width":500}
        ]));
        assert_eq!(layout.order, [3, 2, 0, 1]);
        assert_eq!(layout.width, [330, 100, 105, 199]);
    }

    #[test]
    fn stale_results_are_invalidated_and_cancellation_reaches_the_worker() {
        let mut f = Files::default();
        f.listed(r"C:\work".into(), sample());
        let cancel = Arc::new(AtomicBool::new(false));
        f.cancel = Some(cancel.clone());
        let operation = f.operation;
        f.reset();
        assert!(cancel.load(AtomicOrder::Acquire));
        assert_ne!(f.operation, operation);
        assert!(f.rows.is_empty() && f.directory.is_empty() && !f.loaded && !f.transferring());
    }

    #[test]
    fn dialog_multiselect_and_utf16_input_resolve_relative_folders() {
        let names = wide("C:\\work\0a.txt\0b.txt\0");
        assert_eq!(
            selected_paths(&names).unwrap(),
            [
                PathBuf::from(r"C:\work\a.txt"),
                PathBuf::from(r"C:\work\b.txt")
            ]
        );
        let mut e = Edit::default();
        for u in "🔎資料".encode_utf16() {
            e.input(u);
        }
        assert_eq!(e.value, "🔎資料");
        assert_eq!(
            directory_path(r"C:\work", &e.value).unwrap(),
            r"C:\work\🔎資料"
        );
        assert_eq!(parent(r"C:\work\"), r"C:\");
        assert_eq!(parent(r"C:\"), r"C:\");
        e.anchor = 0;
        e.replace("d");
        assert_eq!(e.value, "d");
    }

    #[test]
    fn remote_manifest_stays_below_the_selected_source_and_destination() {
        let rows = sample();
        let root = &rows[..1];
        let folder =
            json!({"sourcePath":r"C:\work\d","relativePath":"d","directory":true,"size":0});
        let file =
            json!({"sourcePath":r"C:\work\d\a","relativePath":r"d\a","directory":false,"size":5});
        assert!(approved_paths(root, &[folder.clone(), file.clone()]).is_ok());
        let mut other = file.clone();
        other["sourcePath"] = json!(r"C:\elsewhere\a");
        assert!(approved_paths(root, &[folder.clone(), other]).is_err());
        assert!(approved_paths(root, &[folder.clone(), file.clone(), file]).is_err());
        for path in [
            r"..\a",
            r"C:\a",
            r"\rooted",
            r"folder\..\x",
            "aux.txt",
            "a:b",
            "LPT3",
            "d/NUL",
            "a.",
            "b ",
        ] {
            assert!(relative(path).is_err(), "{path}");
        }
        assert!(
            listing(
                r"C:\one",
                &json!([{"name":"a","directory":false,"path":r"C:\two\a"}])
            )
            .is_err()
        );
    }
}
