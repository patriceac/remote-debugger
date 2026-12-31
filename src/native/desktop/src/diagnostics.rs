//! Viewer-side read-only tools. Every request is bound to the active viewer
//! and desktop. No raw operation strings or JSON are sent to the receiver.
use crate::{
    App, Event,
    draw::*,
    model::{Action, Page, View},
    preferences::{Language, read_json, write_file},
    window::text_fields::{Bar, Field, TextBox, Undo},
};
use rd_controller::Session;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering as Memory},
    },
    time::Instant,
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
use windows_sys::{
    Win32::{
        Foundation::{HWND, RECT},
        Globalization::{SCRIPT_ANALYSIS, SCRIPT_LOGATTR, ScriptBreak},
        Graphics::Gdi::*,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::w,
};

const COLUMNS: [&str; 6] = ["pid", "name", "cpu", "ram", "responding", "window"];
const WIDTHS: [i32; 6] = [80, 240, 100, 110, 100, 300];
pub(super) const OPERATIONS: [&str; 13] = [
    "status",
    "processes",
    "process.info",
    "system",
    "network",
    "events",
    "services",
    "windows",
    "files",
    "file.info",
    "maintenance.status",
    "maintenance.verifyRD",
    "history",
];
const ROW: i32 = 21;
const MAX_EDIT: usize = 32767;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolAction {
    Refresh,
    Sort(usize),
    Select(u32),
    Operations,
    Choose(usize),
    Pid,
    Step(i8),
    Arguments,
    Execute,
    Cancel,
    Result,
    Page(i8),
    Side(i8),
}
use ToolAction as A;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Process {
    pid: u32,
    name: String,
    cpu_percent_total_machine: Option<f64>,
    working_set_bytes: Option<u64>,
    responding: Option<bool>,
    window: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Processes {
    processes: Vec<Process>,
    sample_end_utc: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Volume {
    name: String,
    ready: bool,
    free_bytes: Option<u64>,
    total_bytes: Option<u64>,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Summary {
    cpu_percent_total_machine: Option<f64>,
    physical_memory_total_bytes: Option<u64>,
    physical_memory_available_bytes: Option<u64>,
    volumes: Vec<Volume>,
}

fn number(lang: Language, n: f64) -> String {
    let s = format!("{n:.1}");
    if matches!(lang, Language::French | Language::Spanish) {
        s.replace('.', ",")
    } else {
        s
    }
}
fn bytes(lang: Language, n: u64) -> String {
    if n < 1 << 20 {
        lang.text("Kibibytes")
            .replace("{0:F0}", &format!("{:.0}", n as f64 / 1024.))
    } else {
        lang.text("Mebibytes")
            .replace("{0:F1}", &number(lang, n as f64 / 1048576.))
    }
}
fn clock(at: OffsetDateTime) -> String {
    let t = at.to_offset(UtcOffset::local_offset_at(at).unwrap_or(UtcOffset::UTC));
    format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second())
}
impl Summary {
    fn volumes(&self, lang: Language) -> String {
        if self.volumes.is_empty() {
            return lang.text("VolumesUnavailable").into();
        }
        let rows = self
            .volumes
            .iter()
            .map(|vol| {
                let name = vol.name.trim_end_matches(['\\', '/']);
                if !vol.ready {
                    return lang.text("VolumeUnavailable").replace("{0}", name);
                }
                if let (Some(free), Some(total)) = (vol.free_bytes, vol.total_bytes) {
                    lang.text("VolumeSpace")
                        .replace("{1}", &bytes(lang, free))
                        .replace("{2}", &bytes(lang, total))
                        .replace("{0}", name)
                } else {
                    lang.text("VolumeReady").replace("{0}", name)
                }
            })
            .collect::<Vec<_>>();
        format!("{}{}", lang.text("VolumesPrefix"), rows.join(" · "))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SavedColumn {
    id: String,
    width: f64,
    order: i32,
}

fn columns(saved: Vec<Option<SavedColumn>>) -> Vec<(usize, i32)> {
    let mut defs = Vec::new();
    for column in saved.into_iter().flatten() {
        if let Some(i) = COLUMNS.iter().position(|&id| column.id == id)
            && !defs.iter().any(|&(n, _, _)| n == i)
        {
            let width = if (32.0..=4000.0).contains(&column.width) {
                column.width.round_ties_even() as i32
            } else {
                WIDTHS[i]
            };
            defs.push((i, width, u32::try_from(column.order).unwrap_or(u32::MAX)));
        }
    }
    defs.sort_by_key(|col| col.2);
    for (i, &width) in WIDTHS.iter().enumerate() {
        if !defs.iter().any(|&(n, _, _)| n == i) {
            defs.push((i, width, u32::MAX));
        }
    }
    defs.into_iter().map(|(i, w, _)| (i, w)).collect()
}

fn process_headers(lang: Language) -> [&'static str; 6] {
    [
        "PID",
        lang.text("Application"),
        "CPU %",
        lang.text("RamMib"),
        lang.text("Responding"),
        lang.text("Window"),
    ]
}

impl Process {
    fn cells(&self, lang: Language) -> [String; 6] {
        let missing = || "—".to_owned();
        [
            self.pid.to_string(),
            if self.name.is_empty() {
                lang.text("Unavailable").into()
            } else {
                self.name.clone()
            },
            self.cpu_percent_total_machine
                .map(|n| number(lang, n))
                .unwrap_or_else(missing),
            self.working_set_bytes
                .map(|n| number(lang, n as f64 / 1048576.))
                .unwrap_or_else(missing),
            self.responding
                .map(|v| lang.text(if v { "Yes" } else { "NotResponding" }).into())
                .unwrap_or_else(missing),
            if self.window.trim().is_empty() {
                missing()
            } else {
                self.window.clone()
            },
        ]
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum HeaderDrag {
    Resize(usize, i32, i32),
    Reorder(usize, i32, usize),
}

struct Table {
    rows: Vec<Process>,
    indices: Vec<usize>,
    columns: Vec<(usize, i32)>,
    header: Rect,
    drag: Option<HeaderDrag>,
    sort: usize,
    descending: bool,
    selected: Option<u32>,
    first: usize,
    visible: usize,
    horizontal: i32,
    max_horizontal: i32,
    filter: String,
    summary: Summary,
    at: Option<String>,
    loading: bool,
    error: bool,
    last_request: Option<Instant>,
}
impl Default for Table {
    fn default() -> Self {
        Self {
            rows: vec![],
            indices: vec![],
            columns: vec![],
            header: Rect::default(),
            drag: None,
            sort: 2,
            descending: true,
            selected: None,
            first: 0,
            visible: 1,
            horizontal: 0,
            max_horizontal: 0,
            filter: String::new(),
            summary: Summary::default(),
            at: None,
            loading: false,
            error: false,
            last_request: None,
        }
    }
}

fn compare<T: PartialOrd>(a: Option<T>, b: Option<T>, desc: bool) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (Some(a), Some(b)) => if desc {
            b.partial_cmp(&a)
        } else {
            a.partial_cmp(&b)
        }
        .unwrap_or(Ordering::Equal),
    }
}
impl Table {
    fn layout(&self) -> Value {
        Value::Array(self.columns.iter().enumerate().map(|(order, &(id,width))| {
            json!({"Id": COLUMNS[id], "Width": width, "Order": order})
        }).collect())
    }

    fn header_at(&self, x: i32, y: i32) -> Option<HeaderDrag> {
        if !self.header.contains(x, y) {
            return None;
        }
        let mut edge = self.header.0 - self.horizontal;
        for (i, &(_, width)) in self.columns.iter().enumerate() {
            edge += width;
            if (edge - x).abs() <= 4 {
                return Some(HeaderDrag::Resize(i, x, width));
            }
            if x < edge {
                return Some(HeaderDrag::Reorder(i, x, i));
            }
        }
        None
    }

    fn move_header(&mut self, x: i32) {
        match self.drag {
            Some(HeaderDrag::Resize(slot, at, width)) => {
                self.columns[slot].1 = (width + x - at).clamp(32, 4000);
            }
            Some(HeaderDrag::Reorder(from, at, _)) => {
                let mut edge = self.header.0 - self.horizontal;
                let to = if (x - at).abs() < 5 {
                    from
                } else {
                    self.columns
                        .iter()
                        .position(|&(_, width)| {
                            edge += width;
                            x < edge
                        })
                        .unwrap_or(self.columns.len() - 1)
                };
                self.drag = Some(HeaderDrag::Reorder(from, at, to));
            }
            None => (),
        }
    }

    fn finish_header(&mut self, cancel: bool) -> Option<usize> {
        match self.drag.take()? {
            HeaderDrag::Resize(slot, _, width) if cancel => self.columns[slot].1 = width,
            HeaderDrag::Reorder(from, _, to) if !cancel => {
                if from == to {
                    return Some(self.columns[from].0);
                }
                let item = self.columns.remove(from);
                self.columns.insert(to, item);
            }
            _ => (),
        }
        None
    }

    fn fit_header(&mut self, slot: usize, lang: Language, dpi: u32) {
        let column = self.columns[slot].0;
        // Measure with the same font and logical units as the painted table.
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        if dc.is_null() {
            return;
        }
        let c = Canvas::new(dc, dpi, Palette::new(false));
        let measure = |text: &str| c.measure(text, 14, false, 0).0;
        let mut width = measure(process_headers(lang)[column]) + 36;
        for &idx in &self.indices {
            width = width.max(measure(&self.rows[idx].cells(lang)[column]) + 16);
            if width >= 4000 {
                break;
            }
        }
        self.columns[slot].1 = width.clamp(32, 4000);
        unsafe {
            DeleteDC(dc);
        }
    }

    fn reorder(&mut self, top: Option<u32>) {
        let rows = &self.rows;
        let filter = self.filter.to_lowercase();
        self.indices = (0..rows.len())
            .filter(|&i| {
                let row = &rows[i];
                filter.is_empty()
                    || row.name.to_lowercase().contains(&filter)
                    || row.window.to_lowercase().contains(&filter)
                    || row.pid.to_string().contains(&filter)
            })
            .collect();
        let desc = self.descending;
        match self.sort {
            1 | 5 => self.indices.sort_by_cached_key(|&i| {
                let key = if self.sort == 1 {
                    &rows[i].name
                } else {
                    &rows[i].window
                }
                .to_lowercase();
                if desc {
                    (String::new(), std::cmp::Reverse(key))
                } else {
                    (key, std::cmp::Reverse(String::new()))
                }
            }),
            _ => self.indices.sort_by(|&i, &j| {
                let (a, b) = (&rows[i], &rows[j]);
                match self.sort {
                    0 => compare(Some(a.pid), Some(b.pid), desc),
                    2 => compare(
                        a.cpu_percent_total_machine,
                        b.cpu_percent_total_machine,
                        desc,
                    ),
                    3 => compare(a.working_set_bytes, b.working_set_bytes, desc),
                    _ => compare(a.responding, b.responding, desc),
                }
            }),
        }
        if let Some(i) = self.index(top) {
            self.first = i;
        }
        if self.index(self.selected).is_none() {
            self.selected = None;
        }
        self.first = self
            .first
            .min(self.indices.len().saturating_sub(self.visible));
    }
    fn index(&self, pid: Option<u32>) -> Option<usize> {
        let pid = pid?;
        self.indices.iter().position(|&i| self.rows[i].pid == pid)
    }
    fn select(&mut self, index: usize) -> Option<u32> {
        let i = index.min(self.indices.len().saturating_sub(1));
        let id = self.rows[*self.indices.get(i)?].pid;
        self.selected = Some(id);
        self.first = self
            .first
            .min(i)
            .max((i + 1).saturating_sub(self.visible.max(1)));
        Some(id)
    }
    fn accept(&mut self, sample: Processes) {
        let top = self.indices.get(self.first).map(|&i| self.rows[i].pid);
        self.rows = sample.processes;
        self.at = Some(clock(
            sample
                .sample_end_utc
                .as_deref()
                .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
                .unwrap_or_else(OffsetDateTime::now_utc),
        ));
        self.reorder(top);
        self.error = false;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    path: Option<String>,
    log: Option<String>,
    count: Option<u32>,
}
#[derive(Debug)]
enum Query {
    Status,
    Processes,
    Process(u32),
    System,
    Network,
    Events(String, u32),
    Services,
    Windows(u32),
    Files(String),
    File(String),
    MaintenanceStatus,
    VerifyInstallation,
    History,
}
impl Query {
    fn parse(name: &str, text: &str, pid: u32, language: Language) -> Result<Self, String> {
        let object: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let fields = object
            .as_object()
            .ok_or_else(|| language.text("ArgumentsMustBeObject").to_owned())?;
        if fields.keys().any(|k| k.eq_ignore_ascii_case("pid")) {
            return Err(language.text("DiagnosticPidReserved").into());
        }
        let wrong = || language.text("InvalidJsonArguments").to_owned();
        let args: Arguments = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let path = || {
            args.path
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or_else(wrong)
        };
        match (name, fields.len()) {
            ("status", 0) => Ok(Self::Status),
            ("processes", 0) => Ok(Self::Processes),
            ("process.info", 0) if (1..=i32::MAX as u32).contains(&pid) => Ok(Self::Process(pid)),
            ("system", 0) => Ok(Self::System),
            ("network", 0) => Ok(Self::Network),
            ("events", 2) => Ok(Self::Events(
                args.log
                    .filter(|l| matches!(l.as_str(), "Application" | "System"))
                    .ok_or_else(wrong)?,
                args.count
                    .filter(|n| (1..=100).contains(n))
                    .ok_or_else(wrong)?,
            )),
            ("services", 0) => Ok(Self::Services),
            ("windows", 0) if pid <= i32::MAX as u32 => Ok(Self::Windows(pid)),
            ("files", 0) => Ok(Self::Files(String::new())),
            ("files", 1) => Ok(Self::Files(path()?)),
            ("file.info", 1) => Ok(Self::File(path()?)),
            ("maintenance.status", 0) => Ok(Self::MaintenanceStatus),
            ("maintenance.verifyRD", 0) => Ok(Self::VerifyInstallation),
            ("history", 0) => Ok(Self::History),
            _ => Err(wrong()),
        }
    }
    fn read(self, session: &Session) -> io::Result<Value> {
        match self {
            Self::Status => session.status(),
            Self::Processes => session.processes(),
            Self::Process(pid) => session.process_info(pid),
            Self::System => session.system(),
            Self::Network => session.network(),
            Self::Events(log, count) => session.events(&log, count),
            Self::Services => session.services(),
            Self::Windows(pid) => session.windows(pid),
            Self::Files(path) => session.list_files(&path),
            Self::File(path) => session.file_info(&path),
            Self::MaintenanceStatus => session.maintenance_status(),
            Self::VerifyInstallation => session.verify_installation(),
            Self::History => session.history(),
        }
    }
}

// AltGr is reported as Ctrl+Alt on Windows. Do not treat printable JSON
// characters such as {, }, @ and backslash as editing shortcuts.
pub(super) fn text_ctrl() -> bool {
    unsafe { GetKeyState(VK_CONTROL as i32) < 0 && GetKeyState(VK_MENU as i32) >= 0 }
}

pub(super) fn text_steps(
    text: &str,
    caret: usize,
    anchor: usize,
    ctrl: bool,
    shift: bool,
) -> (usize, usize) {
    if !shift && caret != anchor {
        return (caret.min(anchor), caret.max(anchor));
    }
    let (left, right) = text.split_at(caret);
    if ctrl {
        let word = |c: char| !c.is_whitespace();
        return (
            left.trim_end().trim_end_matches(word).len(),
            text.len() - right.trim_start_matches(word).trim_start().len(),
        );
    }
    (
        left.char_indices().next_back().map_or(0, |(i, _)| i),
        caret + right.chars().next().map_or(0, char::len_utf8),
    )
}

pub(super) fn word_span(text: &str, position: usize) -> std::ops::Range<usize> {
    let (left, right) = text.split_at(position);
    let class = |ch: char| (ch.is_whitespace(), ch.is_alphanumeric() || ch == '_');
    let Some(ch) = right.chars().next().or_else(|| left.chars().next_back()) else {
        return 0..0;
    };
    let same = |other: char| class(other) == class(ch) && !matches!(other, '\n' | '\r');
    left.trim_end_matches(same).len()..text.len() - right.trim_start_matches(same).len()
}

// Collect visual line starts only. Selection, undo and the JSON parser always
// operate on the original UTF-8 bytes, including any explicit line endings.
fn wrap_line(line: &str, start: usize, width: usize, rows: &mut Vec<usize>) {
    let units: Vec<_> = line.encode_utf16().collect();
    let mut attrs = vec![SCRIPT_LOGATTR::default(); units.len()];
    // SAFETY: the editable input is bounded by MAX_EDIT. Uniscribe writes
    // exactly one LOGATTR per UTF-16 unit. The default script handles mixed text.
    let measured = unsafe {
        ScriptBreak(
            units.as_ptr(),
            units.len() as i32,
            &SCRIPT_ANALYSIS::default(),
            attrs.as_mut_ptr(),
        ) >= 0
    };
    let mut unit = 0;
    let chars: Vec<_> = line
        .char_indices()
        .map(|(i, ch)| {
            let soft = measured && attrs[unit]._bitfield & 1 != 0; // fSoftBreak
            unit += ch.len_utf16();
            (i, soft)
        })
        .collect();
    let mut first = 0;
    while first + width < chars.len() {
        let edge = first + width;
        // The Windows EDIT control includes a space at the right margin
        // with the preceding line, without adding an empty final row.
        first = if line.as_bytes()[chars[edge].0] == b' ' {
            edge + 1
        } else {
            (first + 1..=edge)
                .rev()
                .find(|&i| chars[i].1)
                .unwrap_or(edge)
        };
        if let Some(&(offset, _)) = chars.get(first) {
            rows.push(start + offset);
        }
    }
}

#[derive(Default)]
struct Editor {
    text: String,
    undo: Undo,
    vertical: Bar,
    horizontal: Bar,
    longest: usize,
    starts: Vec<usize>,
    wrap: usize,
    trailing: bool,
    caret: usize,
    anchor: usize,
    top: usize,
    left: usize,
    bounds: Rect,
    dpi: u32,
    cell: i32,
    line: i32,
    width: usize,
    height: usize,
}
impl Editor {
    fn new(text: &str) -> Self {
        let mut editor = Self::default();
        editor.set(text.to_owned());
        editor
    }
    fn set(&mut self, text: String) {
        self.text = text;
        self.undo = Undo::default();
        self.vertical = Bar::default();
        self.horizontal = Bar::default();
        self.top = 0;
        self.left = 0;
        self.caret = 0;
        self.anchor = 0;
        self.reindex();
    }
    fn reindex(&mut self) {
        self.trailing = false;
        self.longest = 0;
        self.starts.clear();
        let mut start = 0;
        for line in self.text.split('\n') {
            self.starts.push(start);
            let count = line.chars().count();
            self.longest = self.longest.max(count);
            if self.wrap > 0 && count > self.wrap {
                wrap_line(line, start, self.wrap, &mut self.starts);
            }
            start += line.len() + 1;
        }
    }
    fn reflow(&mut self, width: usize) {
        if self.wrap == width {
            return;
        }
        let first = self.starts.get(self.top).copied().unwrap_or_default();
        let visible = (self.top..self.top + self.height).contains(&self.current().0);
        self.wrap = width;
        self.reindex();
        self.top = self
            .starts
            .partition_point(|&i| i <= first)
            .saturating_sub(1);
        self.left = 0;
        if visible {
            self.select(self.caret, true);
        }
    }
    fn line_end(&self, row: usize) -> usize {
        self.starts.get(row + 1).map_or(self.text.len(), |&i| {
            i - usize::from(self.text.as_bytes()[i - 1] == b'\n')
        })
    }
    fn position(&self, row: usize, col: usize) -> usize {
        let Some(&start) = self.starts.get(row) else {
            return self.text.len();
        };
        let end = self.line_end(row);
        self.text[start..end]
            .char_indices()
            .nth(col)
            .map_or(end, |(i, _)| start + i)
    }
    fn current(&self) -> (usize, usize) {
        let row = self
            .starts
            .partition_point(|&i| i <= self.caret)
            .saturating_sub(1 + usize::from(self.trailing));
        let start = self.starts.get(row).copied().unwrap_or_default();
        (row, self.text[start..self.caret].chars().count())
    }
    fn select(&mut self, end: usize, extend: bool) {
        self.select_at(end, extend, None);
    }
    fn select_at(&mut self, end: usize, extend: bool, row: Option<usize>) {
        // The end of one soft line and the start of the next share a byte offset.
        self.trailing = row.is_some_and(|r| self.starts.get(r + 1) == Some(&end));
        self.caret = end;
        if !extend {
            self.anchor = end;
        }
        let (row, col) = self.current();
        self.top = self
            .top
            .min(row)
            .max((row + 1).saturating_sub(self.height.max(1)));
        self.left = if self.wrap > 0 {
            0
        } else {
            self.left
                .min(col)
                .max((col + 1).saturating_sub(self.width.max(1)))
        };
    }
    // Keep advances in physical pixels. Rounding each glyph to a logical
    // coordinate would accumulate a noticeable hit-test error at 125% DPI.
    fn pixels(&self, v: i32) -> i32 {
        (v as f64 * self.dpi.max(96) as f64 / 96.).round_ties_even() as i32
    }
    fn logical(&self, v: i32) -> i32 {
        (v as f64 * 96. / self.dpi.max(96) as f64).round_ties_even() as i32
    }
    fn origin(&self) -> (i32, i32) {
        (
            self.pixels(self.bounds.0) + 1 + (self.cell + 1) / 2,
            self.pixels(self.bounds.1) + 2,
        )
    }
    fn click(&mut self, x: i32, y: i32, extend: bool, word: bool) {
        let (ox, oy) = self.origin();
        let row = (self.pixels(y) - oy).div_euclid(self.line.max(1));
        let col = (self.pixels(x) - ox + self.cell / 2).div_euclid(self.cell.max(1));
        let row = self
            .top
            .saturating_add_signed(row.max(if extend { -1 } else { 0 }) as isize);
        let at = self.position(
            row,
            self.left
                .saturating_add_signed(col.max(if extend { -1 } else { 0 }) as isize),
        );
        if word {
            let span = word_span(&self.text, at);
            self.anchor = span.start;
            self.select(span.end, true);
        } else {
            self.select_at(at, extend, Some(row));
        }
    }
    fn selection(&self) -> std::ops::Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }
    fn replace(&mut self, input: &str) {
        let selected = self.selection();
        if self.text.len() - selected.len() + input.len() > MAX_EDIT {
            return;
        }
        let next = selected.start + input.len();
        if selected.is_empty() && input.is_empty() {
            return;
        }
        self.undo
            .remember(&self.text, self.caret, self.anchor, input);
        self.text.replace_range(selected, input);
        self.reindex();
        self.select(next, false);
    }
    fn key(&mut self, key: u16, ctrl: bool, shift: bool, read_only: bool) -> bool {
        let (row, col) = self.current();
        let (prev, next) = text_steps(&self.text, self.caret, self.anchor, ctrl, shift);
        let new = match key {
            VK_A if ctrl => {
                self.anchor = 0;
                self.select(self.text.len(), true);
                return true;
            }
            VK_HOME if ctrl => 0,
            VK_END if ctrl => self.text.len(),
            VK_HOME => self.starts.get(row).copied().unwrap_or(0),
            VK_END => {
                self.select_at(self.line_end(row), shift, Some(row));
                return true;
            }
            VK_LEFT => prev,
            VK_RIGHT => next,
            VK_UP | VK_PRIOR | VK_DOWN | VK_NEXT => {
                let dst = if matches!(key, VK_PRIOR | VK_NEXT) {
                    // EDIT keeps the caret in the same screen row and overlaps
                    // one line between pages. At the scroll limit it stays put.
                    let page = self.height.saturating_sub(1).max(1);
                    let screen_row = row
                        .saturating_sub(self.top)
                        .min(self.height.saturating_sub(1));
                    self.top = if key == VK_PRIOR {
                        self.top.saturating_sub(page)
                    } else {
                        (self.top + page).min(self.starts.len().saturating_sub(self.height))
                    };
                    self.top + screen_row
                } else if key == VK_UP {
                    row.saturating_sub(1)
                } else {
                    (row + 1).min(self.starts.len().saturating_sub(1))
                };
                self.select_at(self.position(dst, col), shift, Some(dst));
                return true;
            }
            VK_BACK | VK_DELETE if !read_only => {
                if self.caret == self.anchor {
                    self.anchor = if key == VK_BACK { prev } else { next };
                }
                self.replace("");
                return true;
            }
            VK_RETURN | VK_SPACE => return true, // text is delivered by WM_CHAR
            _ => return false,
        };
        self.select(new, shift);
        true
    }
    fn scroll(&mut self, delta: i32) {
        self.top = (self.top as i32 - delta * 3)
            .clamp(0, self.starts.len().saturating_sub(self.height) as i32)
            as usize;
    }
    fn draw(&mut self, c: &Canvas, b: Rect, focused: bool, read_only: bool) {
        let p = c.colors;
        self.bounds = b;
        if b.2 < 26 || b.3 < 12 {
            return;
        }
        c.fill(b, if focused { TEAL } else { p.border });
        c.fill(b.inset(1, 1), p.surface);
        let points = if read_only { 9 } else { 10 };
        self.dpi = c.dpi;
        let bottom;
        let across;
        let outer = b.scaled(c.dpi);
        // SAFETY: offscreen drawing uses the UI-owned DC. Restore the selected
        // font and clip before releasing the temporary Consolas font.
        unsafe {
            let save = SaveDC(c.dc);
            let font = CreateFontW(
                -((c.dpi as i32 * points + 36) / 72),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                DEFAULT_QUALITY as u32,
                0,
                w!("Consolas"),
            );
            let old = SelectObject(c.dc, font);
            let mut metric = TEXTMETRICW::default();
            GetTextMetricsW(c.dc, &mut metric);
            self.cell = metric.tmAveCharWidth.max(1);
            self.line = metric.tmHeight.max(1);
            let (x, y0) = self.origin();
            let edge = (outer.right - c.scale(17) - (x - outer.left)).max(x + 1);
            self.width = ((edge - x) / self.cell).max(1) as usize;
            across = if read_only {
                (self.longest + 1).saturating_sub(self.width)
            } else {
                0
            };
            bottom = if read_only && across > 0 && b.3 >= 40 {
                14
            } else {
                0
            };
            let end = outer.bottom - c.scale(bottom) - 2;
            self.height = ((end - y0) / self.line).max(1) as usize;
            self.reflow(if read_only { 0 } else { self.width });
            self.top = self.top.min(self.starts.len().saturating_sub(self.height));
            self.left = self.left.min(across);
            IntersectClipRect(c.dc, x, y0, edge, end);
            let fill = |left, top, right, color| {
                let brush = CreateSolidBrush(rgb(color));
                FillRect(
                    c.dc,
                    &RECT {
                        left,
                        top,
                        right,
                        bottom: top + self.line,
                    },
                    brush,
                );
                DeleteObject(brush);
            };
            let selected = self.selection();
            let caret = focused.then(|| self.current());
            for (i, &start) in self
                .starts
                .iter()
                .enumerate()
                .skip(self.top)
                .take(self.height + 1)
            {
                let end = self.line_end(i);
                let y = y0 + (i - self.top) as i32 * self.line;
                let line = &self.text[start..end];
                let col = |pos: usize| line[..pos.clamp(start, end) - start].chars().count();
                if focused && selected.start < end && selected.end > start && !selected.is_empty() {
                    let pixel = |pos| {
                        x + col(pos).saturating_sub(self.left).min(self.width + 1) as i32
                            * self.cell
                    };
                    fill(
                        pixel(selected.start),
                        y,
                        pixel(selected.end),
                        if p.dark { 0x345367 } else { 0xb3d9fc },
                    );
                }
                let text: String = line.chars().skip(self.left).take(self.width + 8).collect();
                let value = wide(&text);
                SetTextColor(c.dc, rgb(p.text));
                TextOutW(c.dc, x, y, value.as_ptr(), (value.len() - 1) as i32);
                if let Some((r, col)) = caret
                    && r == i
                    && col >= self.left
                    && col - self.left <= self.width + 1
                    && selected.is_empty()
                {
                    let at = (x + (col - self.left) as i32 * self.cell).min(edge - 1);
                    fill(at, y, at + 1, p.text);
                }
            }
            SelectObject(c.dc, old);
            DeleteObject(font);
            c.unclip(save);
        }
        let color = if p.dark { 0x6a6a6a } else { 0xc6c6c6 };
        let track = Rect(b.0 + b.2 - 15, b.1 + 1, 14, b.3 - 2 - bottom);
        let max = self.starts.len().saturating_sub(self.height);
        let thumb = self.vertical.layout(
            track,
            false,
            max as i32,
            self.height as i32,
            self.top as i32,
            10,
        );
        c.fill(track, p.input);
        if max > 0 {
            c.fill(thumb.inset(3, 0), color);
        }
        let track = Rect(b.0 + 1, b.1 + b.3 - bottom - 1, b.2 - 16, bottom);
        let thumb = self.horizontal.layout(
            track,
            true,
            across as i32,
            self.width as i32,
            self.left as i32,
            10,
        );
        if bottom > 0 {
            c.fill(Rect(track.0, track.1, b.2 - 2, bottom), p.input);
            c.fill(thumb.inset(0, 3), color);
        }
    }
}

impl TextBox for Editor {
    fn field(&self) -> Field {
        let (row, col) = self.current();
        let (ox, oy) = self.origin();
        let x = col.saturating_sub(self.left).min(self.width);
        let y = row
            .saturating_sub(self.top)
            .min(self.height.saturating_sub(1));
        Field {
            caret: Rect(
                self.logical(ox + x as i32 * self.cell),
                self.logical(oy + y as i32 * self.line),
                1,
                self.logical(self.line),
            ),
            undo: self.undo.available(),
            selected: self.selection().len(),
            length: self.text.len(),
        }
    }

    fn shortcut(&mut self, hwnd: HWND, key: u16, ctrl: bool, shift: bool, read_only: bool) -> bool {
        let (key, ctrl, shift) = crate::window::text_fields::edit_chord(key, ctrl, shift);
        if read_only && ctrl && matches!(key, VK_V | VK_X) {
            return true;
        }
        if ctrl && key == VK_Z && !read_only {
            self.undo
                .swap(&mut self.text, &mut self.caret, &mut self.anchor);
            self.reindex();
            self.select(self.caret, true);
            return true;
        }
        if ctrl && matches!(key, VK_C | VK_X) {
            let selected = &self.text[self.selection()];
            if !selected.is_empty()
                && crate::clipboard::write_text(hwnd, &selected.replace('\n', "\r\n")).is_ok()
                && !read_only
                && key == VK_X
            {
                self.replace("");
            }
            return true;
        }
        if ctrl && key == VK_V && !read_only {
            if let Ok(text) = crate::clipboard::read_text(hwnd)
                && !text.contains('\0')
            {
                self.replace(&text.replace("\r\n", "\n").replace('\r', "\n"));
            }
            return true;
        }
        self.key(key, ctrl, shift, read_only)
    }
}

fn scroll_track(c: &Canvas, b: Rect, count: usize, visible: usize, first: usize) {
    if b.3 <= 0 {
        return;
    }
    let p = c.colors;
    c.fill(b, p.input);
    if count > visible {
        let height = (b.3 * visible as i32 / count as i32).clamp(10.min(b.3), b.3);
        let offset = ((b.3 - height) as usize * first / (count - visible)) as i32;
        c.fill(
            Rect(b.0 + 3, b.1 + offset, b.2 - 6, height),
            if p.dark { 0x6a6a6a } else { 0xc6c6c6 },
        );
    }
}

struct Diagnostic {
    operation: usize,
    preview: Option<usize>,
    pid: String,
    arguments: Editor,
    output: Editor,
    state: &'static str,
    completed: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
    high_surrogate: Option<u16>,
}
impl Default for Diagnostic {
    fn default() -> Self {
        Self {
            operation: 0,
            preview: None,
            pid: "0".into(),
            arguments: Editor::new("{}"),
            output: Editor::new(""),
            state: "ReadyToRun",
            completed: None,
            cancel: None,
            high_surrogate: None,
        }
    }
}
impl Drop for Diagnostic {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Memory::Release);
        }
    }
}
impl Diagnostic {
    fn highlighted(&self) -> usize {
        self.preview.unwrap_or(self.operation)
    }

    fn choice_key(
        &mut self,
        key: u16,
        alt: bool,
        available: rd_controller::ToolAvailability,
    ) -> bool {
        let current = self.highlighted();
        match key {
            VK_ESCAPE if self.preview.is_some() => self.preview = None,
            VK_TAB | VK_RETURN | VK_SPACE if self.preview.is_some() => {
                self.choose(current);
                return key != VK_TAB;
            }
            VK_UP | VK_DOWN | VK_F4 if alt || key == VK_F4 => {
                if self.preview.is_some() {
                    self.choose(current)
                } else {
                    self.preview = Some(current);
                }
            }
            VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT => {
                let i = match key {
                    VK_HOME | VK_PRIOR => 0,
                    VK_END | VK_NEXT => OPERATIONS.len() - 1,
                    VK_UP => (0..current)
                        .rev()
                        .find(|&i| available.diagnostic(OPERATIONS[i]))
                        .unwrap_or(current),
                    _ => (current + 1..OPERATIONS.len())
                        .find(|&i| available.diagnostic(OPERATIONS[i]))
                        .unwrap_or(current),
                };
                if self.preview.is_some() {
                    self.preview = Some(i)
                } else {
                    self.choose(i)
                }
            }
            _ => return false,
        }
        true
    }

    fn pid_enabled(&self) -> bool {
        matches!(OPERATIONS[self.operation], "process.info" | "windows")
    }
    fn choose(&mut self, i: usize) {
        let Some(&name) = OPERATIONS.get(i) else {
            return;
        };
        self.preview = None;
        if self.operation == i {
            return;
        }
        self.operation = i;
        self.arguments.set(
            match name {
                "events" => "{\n  \"log\": \"Application\",\n  \"count\": 20\n}",
                "file.info" => "{\n  \"path\": \"deployments/essai-1/MonApp.exe\"\n}",
                _ => "{}",
            }
            .into(),
        );
        self.state = "ReadyToRun";
        self.completed = None;
        self.output.set(String::new());
    }
}

#[derive(Default)]
pub struct Diagnostics {
    table: Table,
    editor: Diagnostic,
    identity: String,
}
impl Diagnostics {
    pub(crate) fn scrollbar(&mut self, msg: u32, x: i32, y: i32, enabled: bool) -> bool {
        for field in [&mut self.editor.arguments, &mut self.editor.output] {
            if let Some(pos) = field.vertical.handle(msg, x, y, field.top as i32, enabled) {
                field.top = pos as usize;
                return true;
            }
            if let Some(pos) = field
                .horizontal
                .handle(msg, x, y, field.left as i32, enabled)
            {
                field.left = pos as usize;
                return true;
            }
        }
        false
    }

    pub(crate) fn text_box(&mut self, a: ToolAction) -> Option<&mut dyn TextBox> {
        if self.editor.preview.is_some() {
            return None;
        }
        match a {
            A::Arguments if self.editor.cancel.is_none() => Some(&mut self.editor.arguments),
            A::Result => Some(&mut self.editor.output),
            _ => None,
        }
    }

    pub(super) fn operation(&self) -> (usize, bool) {
        (self.editor.highlighted(), self.editor.preview.is_some())
    }
    pub(super) fn selected_process(&self) -> Option<u32> {
        self.table.selected
    }
    pub(super) fn visible_process(&self, pid: u32, lang: Language) -> Option<(String, String)> {
        let t = &self.table;
        let row = t
            .indices
            .iter()
            .skip(t.first)
            .take(t.visible + 1)
            .filter_map(|&i| t.rows.get(i))
            .find(|row| row.pid == pid)?;
        let labels = process_headers(lang);
        let values = row.cells(lang);
        let summary = [2, 3, 4]
            .map(|i| format!("{} {}", labels[i], values[i]))
            .join(", ");
        Some((format!("{}, PID {pid}", values[1]), summary))
    }
    pub(super) fn displayed_pid(&self) -> &str {
        &self.editor.pid
    }
}

enum ResultData {
    Sample(io::Result<(Processes, Option<Value>)>),
    Read(Arc<AtomicBool>, bool, String),
}
pub struct ToolResult {
    desktop: i64,
    target: String,
    data: ResultData,
}

impl View {
    pub fn draw_tools(&mut self, c: &Canvas, b: Rect) {
        self.diagnostics.table.header = Rect::default();
        let body = b.inset(28, 28);
        if body.2 < 40 || body.3 < 40 {
            return;
        }
        if !self.viewer.tools {
            c.text(
                body,
                self.text("ConnectToContinue"),
                15,
                false,
                c.colors.muted,
                WRAP,
            );
            return;
        }
        match self.page {
            Page::Processes => self.draw_processes(c, body),
            Page::Diagnostics => self.draw_diagnostics(c, body),
            _ => {}
        }
    }

    fn draw_processes(&mut self, c: &Canvas, b: Rect) {
        let Rect(x, y, w, h) = b;
        let p = c.colors;
        let lang = self.language;
        let can_refresh = !self.diagnostics.table.loading && !self.status.ending;
        self.button(
            c,
            Rect(x, y + 4, 100, 38),
            Action::Diagnostic(A::Refresh),
            "Refresh",
            "",
            true,
            can_refresh,
        );
        let t = &mut self.diagnostics.table;
        let measuring = t.at.is_none() && t.loading;
        let status = lang.text(if t.error {
            "MeasurementUnavailable"
        } else if measuring {
            "Measuring"
        } else if t.at.is_some() {
            "MeasurementComplete"
        } else {
            "NoMeasurement"
        });
        let status = if t.filter.is_empty() {
            status.into()
        } else {
            format!("{status} · {} ({})", t.filter, t.indices.len())
        };
        c.text(
            Rect(x + 112, y, w - 112, 46),
            &status,
            14,
            false,
            p.muted,
            LEFT,
        );
        let no_data = || {
            if t.at.is_none() {
                "—".to_owned()
            } else {
                lang.text("Unavailable").to_owned()
            }
        };
        let cpu = t
            .summary
            .cpu_percent_total_machine
            .map(|n| format!("{} %", number(lang, n)))
            .unwrap_or_else(no_data);
        let ram = t
            .summary
            .physical_memory_total_bytes
            .zip(t.summary.physical_memory_available_bytes)
            .filter(|(total, free)| *total > 0 && total >= free)
            .map(|(total, free)| bytes(lang, total - free))
            .unwrap_or_else(no_data);
        let count = if t.at.is_some() {
            t.rows.len().to_string()
        } else {
            "—".into()
        };
        for (i, (label, value)) in [
            ("CPU", cpu.as_str()),
            ("RAM", &ram),
            (lang.text("Processes"), &count),
            (lang.text("MeasuredAt"), t.at.as_deref().unwrap_or("—")),
        ]
        .into_iter()
        .enumerate()
        {
            let left = x + i as i32 * w / 4;
            c.text(
                Rect(left, y + 62, w / 4 - 12, 18),
                label,
                13,
                false,
                p.muted,
                LEFT,
            );
            c.text(
                Rect(left, y + 84, w / 4 - 12, 25),
                value,
                17,
                true,
                p.text,
                LEFT,
            );
        }
        let volumes = if measuring {
            lang.text("VolumesMeasuring").into()
        } else {
            t.summary.volumes(lang)
        };
        let vh = c.measure(&volumes, 13, false, w).1.clamp(18, 72);
        c.text(Rect(x, y + 119, w, vh), &volumes, 13, false, p.muted, WRAP);
        let top = y + 131 + vh;
        let height = y + h - top;
        if height < 30 {
            return;
        }
        c.fill(Rect(x, top, w, height), p.surface);
        if t.columns.is_empty() {
            t.columns = columns(vec![]);
        }
        let headers = process_headers(lang);
        let full = t.columns.iter().map(|(_, width)| width).sum::<i32>();
        let mut visible = (height - 26) / ROW;
        let right = if t.indices.len() > visible as usize {
            16
        } else {
            0
        };
        let bar = if full > w - right { 16 } else { 0 };
        visible = ((height - 26 - bar) / ROW).max(1);
        t.visible = visible as usize;
        t.first = t.first.min(t.indices.len().saturating_sub(t.visible));
        let width = w - if t.indices.len() > t.visible { 16 } else { 0 };
        t.max_horizontal = (full - width).max(0);
        t.horizontal = t.horizontal.clamp(0, t.max_horizontal);
        let list = Rect(x, top, width, height - bar);
        t.header = Rect(x, top, width, 25);
        let clip = c.clip(list);
        let mut left = x - t.horizontal;
        c.fill(Rect(x, top + 25, width, 1), p.border);
        for (slot, &(i, cw)) in t.columns.iter().enumerate() {
            let start = left.max(x);
            let end = (left + cw).min(x + width);
            if end > start {
                let area = Rect(start, top, end - start, 25);
                let action = Action::Diagnostic(A::Sort(i));
                self.areas.push((area, action));
                if self.pointer == Some(action) {
                    c.fill(area, p.input);
                }
                if matches!(t.drag, Some(HeaderDrag::Reorder(from, _, to)) if from != to && slot == to)
                {
                    c.fill(Rect(start, top, end - start, 3), TEAL);
                }
                let arrow = if i != t.sort {
                    ""
                } else if t.descending {
                    "  ▼"
                } else {
                    "  ▲"
                };
                c.text(
                    Rect(left + 6, top, cw - 12, 25),
                    &format!("{}{arrow}", headers[i]),
                    14,
                    false,
                    p.text,
                    if matches!(i, 0 | 2 | 3) { RIGHT } else { LEFT },
                );
                c.fill(Rect(left + cw - 1, top + 3, 1, 20), p.border);
            }
            left += cw;
        }
        for (n, &idx) in t
            .indices
            .iter()
            .skip(t.first)
            .take(t.visible + 1)
            .enumerate()
        {
            let row = &t.rows[idx];
            let row_y = top + 26 + n as i32 * ROW;
            if row_y >= top + height - bar {
                break;
            }
            let area = Rect(x, row_y, width, ROW.min(top + height - bar - row_y));
            let action = Action::Diagnostic(A::Select(row.pid));
            self.areas.push((area, action));
            let selected = t.selected == Some(row.pid);
            if selected {
                c.fill(area, if p.dark { 0x304554 } else { 0xcce8ff });
            } else if self.pointer == Some(action) {
                c.fill(area, p.input);
            }
            let values = row.cells(lang);
            left = x - t.horizontal;
            for &(i, cw) in &t.columns {
                c.text(
                    Rect(left + 6, row_y, cw - 12, ROW),
                    &values[i],
                    14,
                    false,
                    p.text,
                    if matches!(i, 0 | 2 | 3) { RIGHT } else { LEFT },
                );
                left += cw;
            }
        }
        c.unclip(clip);
        if width < w {
            let b = Rect(x + width, top + 26, 16, height - 26 - bar);
            scroll_track(c, b, t.indices.len(), t.visible, t.first);
            for (offset, dir) in [(0, -1), (b.3 / 2, 1)] {
                self.areas.push((
                    Rect(b.0, b.1 + offset, b.2, b.3 / 2),
                    Action::Diagnostic(A::Page(dir)),
                ));
            }
        }
        if bar > 0 {
            let y = top + height - bar;
            c.fill(Rect(x, y, width, bar), p.input);
            let thumb = (width * width / full).max(12);
            let offset = (width - thumb) * t.horizontal / t.max_horizontal.max(1);
            c.fill(Rect(x + offset, y + 4, thumb, 8), p.border);
            for (pos, dir) in [(0, -1), (width / 2, 1)] {
                self.areas.push((
                    Rect(x + pos, y, width / 2, bar),
                    Action::Diagnostic(A::Side(dir)),
                ));
            }
        }
    }

    fn draw_diagnostics(&mut self, c: &Canvas, b: Rect) {
        let Rect(x, y, w, h) = b;
        let p = c.colors;
        let lang = self.language;
        let running = self.diagnostics.editor.cancel.is_some();
        let enabled = !running && !self.status.ending;
        let identity = if self.diagnostics.identity.is_empty() {
            lang.text("NoAuthenticatedConnection").into()
        } else {
            format!(
                "{} · {}",
                lang.text("VerifiedIdentity"),
                self.diagnostics.identity
            )
        };
        c.text(Rect(x, y, w, 32), &identity, 14, false, p.muted, LEFT);
        let row = y + 32;
        let label = c.measure(lang.text("Action"), 14, false, 0).0 + 4;
        let combo = Rect(
            x + label + 12,
            row + 9,
            (w - label - 385).clamp(100, 190),
            28,
        );
        let pid = Rect(combo.0 + combo.2 + 50, row + 9, 90, 28);
        let run = Rect(pid.0 + pid.2 + 12, row + 4, 92, 38);
        c.text(
            Rect(x, row, label, 46),
            lang.text("Action"),
            14,
            false,
            p.muted,
            LEFT,
        );
        c.text(
            Rect(pid.0 - 38, row, 28, 46),
            "PID",
            14,
            false,
            p.muted,
            LEFT,
        );
        self.button(
            c,
            run,
            Action::Diagnostic(A::Execute),
            "Execute",
            "",
            true,
            enabled
                && self
                    .viewer
                    .available
                    .diagnostic(OPERATIONS[self.diagnostics.editor.operation]),
        );
        self.button(
            c,
            Rect(run.0 + 104, run.1, 82, 38),
            Action::Diagnostic(A::Cancel),
            "Cancel",
            "",
            false,
            running && !self.status.ending,
        );
        let ed = &mut self.diagnostics.editor;
        let pid_enabled = enabled && ed.pid_enabled();
        let field = |r: Rect, active: bool, focus: bool| {
            c.fill(r, if focus { TEAL } else { p.border });
            c.fill(r.inset(1, 1), if active { p.surface } else { p.input });
        };
        field(
            combo,
            enabled,
            self.focus == Some(Action::Diagnostic(A::Operations)),
        );
        field(
            pid,
            pid_enabled,
            self.focus == Some(Action::Diagnostic(A::Pid)),
        );
        c.text(
            Rect(combo.0 + 6, combo.1, combo.2 - 31, 28),
            OPERATIONS[ed.highlighted()],
            14,
            false,
            if enabled { p.text } else { p.muted },
            LEFT,
        );
        c.glyph(
            Rect(combo.0 + combo.2 - 24, combo.1 + 2, 24, 24),
            "Down",
            p.text,
        );
        c.text(
            Rect(pid.0 + 5, pid.1, pid.2 - 24, 28),
            &ed.pid,
            14,
            false,
            if pid_enabled { p.text } else { p.muted },
            LEFT,
        );
        let args = Rect(x, y + 128, w, 98);
        let result = Rect(x, y + 296, w, (h - 296).max(0));
        if enabled {
            self.areas.push((combo, Action::Diagnostic(A::Operations)));
            self.areas.push((args, Action::Diagnostic(A::Arguments)));
        }
        if pid_enabled {
            self.areas.push((pid, Action::Diagnostic(A::Pid)));
        }
        for (dy, step, text) in [(1, 1, "▲"), (14, -1, "▼")] {
            let arrow = Rect(pid.0 + pid.2 - 18, pid.1 + dy, 17, 13);
            c.fill(arrow, p.input);
            c.text(
                arrow,
                text,
                9,
                false,
                if pid_enabled { p.text } else { p.muted },
                CENTER,
            );
            if pid_enabled {
                self.areas.push((arrow, Action::Diagnostic(A::Step(step))));
            }
        }
        c.text(
            Rect(x + 3, y + 78, w - 6, 26),
            lang.text("JsonArguments"),
            14,
            true,
            p.text,
            LEFT,
        );
        c.text(
            Rect(x, y + 104, w, 24),
            lang.text("AdjustArguments"),
            14,
            false,
            p.muted,
            LEFT,
        );
        ed.arguments.draw(
            c,
            args,
            self.focus == Some(Action::Diagnostic(A::Arguments)),
            false,
        );
        let status = format!(
            "{}{}",
            lang.text(ed.state),
            ed.completed.as_deref().unwrap_or_default()
        );
        c.text(Rect(x, y + 226, w, 32), &status, 14, false, p.muted, LEFT);
        c.text(
            Rect(x + 3, y + 270, w - 6, 26),
            lang.text("Result"),
            14,
            true,
            p.text,
            LEFT,
        );
        ed.output.draw(
            c,
            result,
            self.focus == Some(Action::Diagnostic(A::Result)),
            true,
        );
        self.areas.push((result, Action::Diagnostic(A::Result)));
        if result.3 > 0 && ed.output.starts.len() > ed.output.height {
            for (offset, dir) in [(0, -1), (result.3 / 2, 1)] {
                self.areas.push((
                    Rect(x + w - 16, result.1 + offset, 16, result.3 / 2),
                    Action::Diagnostic(A::Page(dir)),
                ));
            }
        }
        if ed.preview.is_some() && enabled {
            let top = combo.1 + combo.3;
            let menu = Rect(combo.0, top, combo.2, OPERATIONS.len() as i32 * 22 + 2);
            c.fill(menu, p.border);
            c.fill(menu.inset(1, 1), p.surface);
            for (index, title) in OPERATIONS.iter().enumerate() {
                let r = Rect(menu.0 + 1, top + 1 + index as i32 * 22, menu.2 - 2, 22);
                let action = Action::Diagnostic(A::Choose(index));
                if !self.viewer.available.diagnostic(title) {
                    c.text(r.inset(5, 0), title, 14, false, p.muted, LEFT);
                    continue;
                }
                let selected = self.pointer == Some(action) || ed.highlighted() == index;
                if selected {
                    c.fill(r, if p.dark { 0x304554 } else { 0xcce8ff });
                }
                c.text(r.inset(5, 0), title, 14, false, p.text, LEFT);
                self.areas.push((r, action));
            }
        }
    }
}

impl App {
    fn tool_session(&self) -> Option<(Session, String)> {
        if self.isolated
            || !self.view.viewer.tools
            || self.view.status.ending
            || !self.view.status.connected
        {
            return None;
        }
        let session = &self.playback.as_ref()?.session;
        let hb = session.latest_heartbeat().ok()?;
        let desktop = hb["desktopGeneration"].as_i64().unwrap_or_default();
        if desktop != self.view.viewer.desktop
            || session.is_android()
            || hb["signedOut"] == true
            || hb["screenShareOnly"] == true
            || !hb["desktopReady"].as_bool().unwrap_or(desktop == 0)
        {
            return None;
        }
        Some((session.clone(), session.target_id().ok()?))
    }

    pub fn tools_open(&mut self) {
        if !matches!(self.view.page, Page::Diagnostics | Page::Processes) {
            return;
        }
        let state = &mut self.view.diagnostics;
        state.editor.preview = None;
        state.editor.high_surrogate = None;
        if let Some(peer) = &self.active_peer {
            state.identity = format!(
                "{} · {}…",
                peer.host,
                peer.fingerprint.chars().take(16).collect::<String>()
            );
        }
        if self.view.page == Page::Processes {
            if state.table.columns.is_empty() {
                state.table.columns = columns(
                    read_json(self.view.root.join("tables/processList.json")).unwrap_or_default(),
                );
            }
            if state.table.rows.is_empty()
                || state
                    .table
                    .last_request
                    .is_none_or(|t| t.elapsed().as_secs() >= 5)
            {
                self.request_processes(false);
            }
        }
    }

    pub fn tools_sample(&mut self, system: &Value) {
        if !self.view.viewer.tools || self.view.status.ending {
            return;
        }
        let table = &mut self.view.diagnostics.table;
        if let Ok(details) = Summary::deserialize(system) {
            table.summary = details;
        }
        if self.view.page == Page::Processes
            && !self.minimized
            && self.local.hidden_since.is_none()
            && table
                .last_request
                .is_none_or(|t| t.elapsed().as_secs() >= 4)
        {
            self.request_processes(true);
        }
    }

    fn request_processes(&mut self, has_system: bool) {
        if self.view.diagnostics.table.loading {
            return;
        }
        let Some((session, target)) = self.tool_session() else {
            return;
        };
        let table = &mut self.view.diagnostics.table;
        table.loading = true;
        table.error = false;
        table.last_request = Some(Instant::now());
        let desktop = self.view.viewer.desktop;
        let id = self.local.generation;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                if session.target_id()? != target {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let sample = serde_json::from_value::<Processes>(session.processes()?)?;
                let summary = if has_system {
                    None
                } else {
                    Some(session.system()?)
                };
                Ok((sample, summary))
            })();
            let _ = tx.send(Event::Diagnostic(
                id,
                ToolResult {
                    desktop,
                    target,
                    data: ResultData::Sample(result),
                },
            ));
        });
    }

    fn run_tool(&mut self) {
        if !self
            .view
            .viewer
            .available
            .diagnostic(OPERATIONS[self.view.diagnostics.editor.operation])
        {
            return;
        }
        let Some((session, target)) = self.tool_session() else {
            return;
        };
        let editor = &mut self.view.diagnostics.editor;
        if editor.cancel.is_some() {
            return;
        }
        let query = Query::parse(
            OPERATIONS[editor.operation],
            &editor.arguments.text,
            editor.pid.parse().unwrap_or(0),
            self.view.language,
        );
        editor.completed = None;
        let query = match query {
            Ok(q) => q,
            Err(message) => {
                editor.state = "InvalidJsonArguments";
                editor.output.set(message);
                return;
            }
        };
        editor.state = "Running";
        editor.output.set(String::new());
        let cancel = Arc::new(AtomicBool::new(false));
        editor.cancel = Some(cancel.clone());
        let desktop = self.view.viewer.desktop;
        let id = self.local.generation;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if cancel.load(Memory::Acquire) {
                return;
            }
            let data = session.target_id().and_then(|current| {
                if current != target {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                query.read(&session)
            });
            if cancel.load(Memory::Acquire) {
                return;
            }
            let ok = data.is_ok();
            let reply = match data {
                Ok(value) => json!({"ok":true,"data":value,"error":null,"message":null}),
                Err(e) => {
                    json!({"ok":false,"error":rd_controller::remote_error_code(&e),"message":e.to_string()})
                }
            };
            let text = serde_json::to_string_pretty(&reply).unwrap_or_default();
            let _ = tx.send(Event::Diagnostic(
                id,
                ToolResult {
                    desktop,
                    target,
                    data: ResultData::Read(cancel, ok, text),
                },
            ));
        });
    }

    pub fn tool_reply(&mut self, r: ToolResult) {
        if self.view.viewer.desktop != r.desktop
            || self
                .tool_session()
                .is_none_or(|(_, target)| target != r.target)
        {
            return;
        }
        match r.data {
            ResultData::Sample(result) => {
                let table = &mut self.view.diagnostics.table;
                table.loading = false;
                match result {
                    Ok((rows, system)) => {
                        if let Some(system) = system {
                            self.view.viewer.charts.accept(&system);
                            table.summary = Summary::deserialize(&system).unwrap_or_default();
                        }
                        table.accept(rows);
                    }
                    Err(_) => {
                        table.error = true;
                        self.view.viewer.charts.stale();
                    }
                }
            }
            ResultData::Read(cancel, ok, text) => {
                let editor = &mut self.view.diagnostics.editor;
                if cancel.load(Memory::Acquire)
                    || !editor
                        .cancel
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &cancel))
                {
                    return;
                }
                editor.cancel = None;
                editor.state = if ok {
                    "CompletedPrefix"
                } else {
                    "ActionFailedSeeResult"
                };
                editor.completed = ok.then(|| clock(OffsetDateTime::now_utc()));
                editor.output.set(text);
            }
        }
        self.dirty = true;
    }

    pub fn process_header_message(
        &mut self,
        msg: u32,
        wp: usize,
        lp: isize,
        x: i32,
        y: i32,
    ) -> bool {
        let t = &mut self.view.diagnostics.table;
        let enabled = self.view.page == Page::Processes
            && !self.view.modal
            && self.view.viewer.tools
            && !self.view.status.ending;
        if t.drag.is_some()
            && (!enabled
                || matches!(
                    msg,
                    WM_CAPTURECHANGED | WM_CANCELMODE | WM_CLOSE | WM_KILLFOCUS
                )
                || msg == WM_KEYDOWN && wp == VK_ESCAPE as usize)
        {
            t.finish_header(true);
            unsafe {
                if GetCapture() == self.hwnd {
                    ReleaseCapture();
                }
            }
            self.dirty = true;
            return msg == WM_KEYDOWN && wp == VK_ESCAPE as usize;
        }
        if !enabled {
            return false;
        }
        match msg {
            WM_SETCURSOR if lp as u16 == HTCLIENT as u16 => {
                let mut pos = windows_sys::Win32::Foundation::POINT::default();
                unsafe {
                    if GetCursorPos(&mut pos) == 0 || ScreenToClient(self.hwnd, &mut pos) == 0 {
                        return false;
                    }
                    let unit = |v: i32| v * 96 / self.dpi as i32;
                    if !matches!(
                        t.drag.or_else(|| t.header_at(unit(pos.x), unit(pos.y))),
                        Some(HeaderDrag::Resize(..))
                    ) {
                        return false;
                    }
                    SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_SIZEWE));
                }
                return true;
            }
            WM_LBUTTONDOWN => {
                let Some(drag) = t.header_at(x, y) else {
                    return false;
                };
                t.drag = Some(drag);
                self.view.pressed = None;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            WM_MOUSEMOVE if t.drag.is_some() => t.move_header(x),
            WM_LBUTTONUP if t.drag.is_some() => {
                t.move_header(x);
                let sort = t.finish_header(false);
                unsafe {
                    ReleaseCapture();
                }
                if let Some(column) = sort {
                    self.tool_action(A::Sort(column));
                    return true;
                }
                self.store_process_columns();
            }
            WM_LBUTTONDBLCLK => {
                let Some(HeaderDrag::Resize(slot, _, _)) = t.header_at(x, y) else {
                    return false;
                };
                t.fit_header(slot, self.view.language, self.dpi);
                self.store_process_columns();
            }
            _ => return false,
        }
        self.dirty = true;
        true
    }

    fn store_process_columns(&self) {
        if !self.isolated {
            let value = self.view.diagnostics.table.layout();
            let _ = write_file(
                self.view.root.join("tables/processList.json"),
                value.to_string().as_bytes(),
            );
        }
    }

    pub fn tools_select(&mut self, action: A, x: i32, y: i32, extend: bool, word: bool) -> bool {
        if self.view.page != Page::Diagnostics || !self.view.viewer.tools || self.view.status.ending
        {
            return false;
        }
        let editor = &mut self.view.diagnostics.editor;
        let field = match action {
            A::Arguments if editor.cancel.is_none() => &mut editor.arguments,
            A::Result => &mut editor.output,
            _ => return false,
        };
        editor.preview = None;
        editor.high_surrogate = None;
        field.click(x, y, extend, word);
        true
    }

    pub fn tool_action(&mut self, a: ToolAction) {
        if self.view.modal || !self.view.viewer.tools || self.view.status.ending {
            return;
        }
        let state = &mut self.view.diagnostics;
        let table = &mut state.table;
        let editor = &mut state.editor;
        let open = editor.preview.take().is_some();
        editor.high_surrogate = None;
        let mut focus = Some(a);
        match a {
            A::Refresh => self.request_processes(false),
            A::Sort(n) if n < COLUMNS.len() => {
                table.descending = table.sort == n && !table.descending;
                table.sort = n;
                table.first = 0;
                table.reorder(None);
                if let Some(index) = table.index(table.selected) {
                    table.select(index);
                }
            }
            A::Select(pid) => {
                if let Some(index) = table.index(Some(pid)) {
                    table.select(index);
                    editor.pid = pid.to_string();
                }
            }
            A::Page(delta) => {
                if self.view.page == Page::Processes {
                    table.first = table
                        .first
                        .saturating_add_signed(table.visible as isize * delta as isize)
                        .min(table.indices.len().saturating_sub(table.visible));
                } else {
                    editor
                        .output
                        .scroll(-i32::from(delta) * (editor.output.height as i32 / 3).max(1));
                }
                focus = None;
            }
            A::Side(delta) => {
                table.horizontal =
                    (table.horizontal + i32::from(delta) * 80).clamp(0, table.max_horizontal);
                focus = None;
            }
            A::Result | A::Arguments => {}
            A::Cancel => {
                if let Some(cancel) = editor.cancel.take() {
                    cancel.store(true, Memory::Release);
                    editor.state = "ActionCancelled";
                    editor
                        .output
                        .set(self.view.language.text("ExecutionInterrupted").into());
                }
                focus = None;
            }
            _ if editor.cancel.is_some() => return,
            A::Operations => editor.preview = (!open).then_some(editor.operation),
            A::Choose(i)
                if OPERATIONS
                    .get(i)
                    .is_some_and(|op| self.view.viewer.available.diagnostic(op)) =>
            {
                editor.choose(i);
                focus = Some(A::Operations);
            }
            A::Pid => {}
            A::Step(n) => {
                editor.pid = editor
                    .pid
                    .parse::<i32>()
                    .unwrap_or(0)
                    .saturating_add(n as i32)
                    .max(0)
                    .to_string();
                focus = Some(A::Pid);
            }
            A::Execute => self.run_tool(),
            _ => return,
        }
        self.view.focus = focus.map(Action::Diagnostic);
        self.dirty = true;
    }

    pub fn tools_scroll(&mut self, delta: i32) {
        let state = &mut self.view.diagnostics;
        if self.view.page == Page::Processes {
            let t = &mut state.table;
            t.first = (t.first as i32 - delta * 3)
                .clamp(0, t.indices.len().saturating_sub(t.visible) as i32)
                as usize;
        } else if self.view.pointer == Some(Action::Diagnostic(A::Arguments)) {
            state.editor.arguments.scroll(delta);
        } else {
            state.editor.output.scroll(delta);
        }
        self.dirty = true;
    }

    pub fn tools_key(&mut self, key: u16) -> bool {
        if self.view.modal
            || !self.view.viewer.tools
            || !matches!(self.view.page, Page::Processes | Page::Diagnostics)
        {
            return false;
        }
        self.dirty = true;
        let focus = match self.view.focus {
            Some(Action::Diagnostic(a)) => Some(a),
            None => None,
            _ => return false,
        };
        let state = &mut self.view.diagnostics;
        if self.view.page == Page::Processes {
            let t = &mut state.table;
            let index = t.index(t.selected).unwrap_or_default();
            let next = match key {
                VK_F5 => {
                    self.request_processes(false);
                    return true;
                }
                VK_ESCAPE if !t.filter.is_empty() => {
                    t.filter.clear();
                    t.reorder(None);
                    return true;
                }
                VK_BACK => {
                    t.filter.pop();
                    t.first = 0;
                    t.reorder(None);
                    return true;
                }
                VK_HOME => 0,
                VK_END => t.indices.len(),
                VK_UP => index.saturating_sub(1),
                VK_DOWN => {
                    if t.selected.is_none() {
                        0
                    } else {
                        index + 1
                    }
                }
                VK_PRIOR => index.saturating_sub(t.visible),
                VK_NEXT => index + t.visible,
                VK_LEFT | VK_RIGHT => {
                    self.tool_action(A::Side(if key == VK_LEFT { -1 } else { 1 }));
                    return true;
                }
                _ => return false,
            };
            if let Some(pid) = t.select(next) {
                state.editor.pid = pid.to_string();
                self.view.focus = Some(Action::Diagnostic(A::Select(pid)));
            }
            return true;
        }
        let editor = &mut state.editor;
        let ctrl = text_ctrl();
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        if editor.preview.is_some() || focus == Some(A::Operations) {
            let alt = unsafe { GetKeyState(VK_MENU as i32) } < 0;
            return editor.choice_key(key, alt, self.view.viewer.available);
        }
        if key == VK_ESCAPE && editor.cancel.is_some() {
            self.tool_action(A::Cancel);
            return true;
        }
        if key == VK_F5 || key == VK_RETURN && ctrl {
            self.run_tool();
            return true;
        }
        if focus == Some(A::Pid) {
            match key {
                VK_UP | VK_DOWN => self.tool_action(A::Step(if key == VK_UP { 1 } else { -1 })),
                VK_BACK => {
                    editor.pid.pop();
                }
                VK_DELETE => editor.pid.clear(),
                _ => return false,
            }
            return true;
        }
        let read_only = focus == Some(A::Result);
        if !read_only && (focus != Some(A::Arguments) || editor.cancel.is_some()) {
            return false;
        }
        let field = if read_only {
            &mut editor.output
        } else {
            &mut editor.arguments
        };
        field.shortcut(self.hwnd, key, ctrl, shift, read_only)
    }

    pub fn tools_char(&mut self, unit: u16) -> bool {
        if self.view.modal
            || !self.view.viewer.tools
            || !matches!(self.view.page, Page::Processes | Page::Diagnostics)
        {
            return false;
        }
        let editor = &mut self.view.diagnostics.editor;
        let ch = match unit {
            0xd800..=0xdbff => {
                editor.high_surrogate = Some(unit);
                return true;
            }
            0xdc00..=0xdfff => {
                let Some(high) = editor.high_surrogate.take() else {
                    return true;
                };
                char::from_u32(0x10000 + ((high as u32 - 0xd800) << 10) + unit as u32 - 0xdc00)
            }
            13 => Some('\n'),
            _ => char::from_u32(unit as u32),
        };
        editor.high_surrogate = None;
        let Some(ch) = ch.filter(|v| !v.is_control() || *v == '\n') else {
            return false;
        };
        if text_ctrl() {
            return false;
        }
        if self.view.page == Page::Processes
            && !ch.is_control()
            && matches!(
                self.view.focus,
                None | Some(Action::Diagnostic(A::Select(_)))
            )
        {
            let t = &mut self.view.diagnostics.table;
            if t.filter.len() < 128 {
                t.filter.push(ch);
                t.first = 0;
                t.reorder(None);
                if let Some(pid) = t.select(0) {
                    editor.pid = pid.to_string();
                }
            }
        } else if editor.cancel.is_none() && self.view.page == Page::Diagnostics {
            match self.view.focus {
                Some(Action::Diagnostic(A::Pid)) if ch.is_ascii_digit() && editor.pid_enabled() => {
                    if let Ok(n) = format!("{}{ch}", editor.pid).parse::<i32>() {
                        editor.pid = n.to_string();
                    }
                }
                Some(Action::Diagnostic(A::Arguments)) => {
                    editor.arguments.replace(ch.encode_utf8(&mut [0; 4]))
                }
                _ => return false,
            }
        } else {
            return false;
        }
        self.dirty = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_sort_keeps_missing_values_last_and_preserves_pid_on_refresh() {
        let rows = || Processes {
            sample_end_utc: None,
            processes: vec![
                Process {
                    pid: 42,
                    name: "Alpha".into(),
                    ..Default::default()
                },
                Process {
                    pid: 12,
                    name: "Beta".into(),
                    cpu_percent_total_machine: Some(3.),
                    ..Default::default()
                },
                Process {
                    pid: 20,
                    name: "Other".into(),
                    cpu_percent_total_machine: Some(3.),
                    ..Default::default()
                },
                Process {
                    pid: 7,
                    name: "Ångström".into(),
                    cpu_percent_total_machine: Some(0.),
                    ..Default::default()
                },
            ],
        };
        let mut table = Table {
            visible: 2,
            ..Default::default()
        };
        table.accept(rows());
        assert_eq!(table.indices, [1, 2, 3, 0]);
        assert_eq!(table.select(1), Some(20));
        table.descending = false;
        table.accept(rows());
        assert_eq!(table.indices, [3, 1, 2, 0]);
        assert_eq!(table.index(table.selected), Some(2));
        table.filter = "ÅNG".into();
        table.reorder(None);
        assert_eq!(table.indices, [3]);
        assert!(table.selected.is_none());
        let d = Diagnostics {
            table,
            ..Default::default()
        };
        let (name, summary) = d.visible_process(7, Language::French).unwrap();
        assert_eq!(name, "Ångström, PID 7");
        assert!(summary.contains("CPU %") && summary.contains(Language::French.text("RamMib")));
        assert!(d.visible_process(20, Language::French).is_none());
    }

    #[test]
    fn legacy_layout_uses_known_columns_valid_widths_and_reorders_them() {
        let saved = serde_json::from_value(json!([{"Id":"cpu","Width":198.5,"Order":1},
            {"Id":"name","Width":30,"Order":0},{"Id":"cpu","Width":200,"Order":2},null]))
        .unwrap();
        assert_eq!(
            columns(saved),
            [(1, 240), (2, 198), (0, 80), (3, 110), (4, 100), (5, 300)]
        );
    }

    #[test]
    fn process_header_gestures_keep_sort_identity_and_round_trip_the_saved_layout() {
        let mut table = Table {
            columns: columns(vec![]),
            header: Rect(200, 80, 640, 25),
            horizontal: 30,
            ..Default::default()
        };
        assert_eq!(table.header_at(250, 105), None);
        table.drag = table.header_at(250, 92);
        table.move_header(300);
        assert_eq!(table.columns[0], (0, 130));
        table.finish_header(true);
        assert_eq!(table.columns[0], (0, 80));
        table.drag = table.header_at(250, 92);
        table.move_header(290);
        table.finish_header(false);
        table.drag = table.header_at(210, 92);
        table.move_header(558);
        table.finish_header(false);
        assert_eq!(&table.columns[..3], &[(1, 240), (2, 100), (0, 120)]);
        table.drag = table.header_at(210, 92);
        assert_eq!(table.finish_header(false), Some(1));
        assert_eq!(
            columns(serde_json::from_value(table.layout()).unwrap()),
            table.columns
        );
    }

    #[test]
    fn status_remains_readable_when_files_and_verification_are_disabled() {
        let available = rd_controller::ToolAvailability::from_heartbeat(&serde_json::json!({
            "filesAvailable":false, "maintenanceAvailable":false
        }));
        let mut editor = Diagnostic::default();
        editor.choose(7);
        editor.choice_key(VK_DOWN, false, available);
        assert_eq!(OPERATIONS[editor.operation], "maintenance.status");
        editor.choice_key(VK_DOWN, false, available);
        assert_eq!(OPERATIONS[editor.operation], "history");
        editor.choice_key(VK_UP, false, available);
        assert_eq!(OPERATIONS[editor.operation], "maintenance.status");
        editor.choice_key(VK_UP, false, available);
        assert_eq!(OPERATIONS[editor.operation], "windows");
    }

    #[test]
    fn dismissing_the_operation_list_preserves_the_edited_json_and_result() {
        let mut ed = Diagnostic::default();
        ed.choose(5);
        ed.arguments.set(r#"{"log":"System","count":1}"#.into());
        ed.output.set("result".into());
        assert!(ed.choice_key(VK_F4, false, Default::default()));
        assert!(ed.choice_key(VK_DOWN, false, Default::default()));
        assert_eq!(ed.highlighted(), 6);
        assert!(ed.choice_key(VK_ESCAPE, false, Default::default()));
        assert_eq!(ed.operation, 5);
        assert_eq!(ed.arguments.text, r#"{"log":"System","count":1}"#);
        assert_eq!(ed.output.text, "result");
        ed.choice_key(VK_DOWN, true, Default::default());
        ed.choice_key(VK_END, false, Default::default());
        ed.choice_key(VK_RETURN, false, Default::default());
        assert_eq!(ed.operation, OPERATIONS.len() - 1);
        assert!(ed.output.text.is_empty() && ed.preview.is_none());
    }

    #[test]
    fn diagnostics_only_parse_typed_read_only_queries() {
        fn parse(name: &str, text: &str, pid: u32) -> Result<Query, String> {
            Query::parse(name, text, pid, Language::English)
        }
        assert!(matches!(
            parse("process.info", "{}", 11),
            Ok(Query::Process(11))
        ));
        assert!(matches!(parse("windows", "{}", 0), Ok(Query::Windows(0))));
        for (name, text) in [
            ("command", "{}"),
            ("maintenance.repairRD", "{}"),
            ("maintenance.verifyRD", r#"{"path":"other"}"#),
            ("maintenance.status", r#"{"count":1}"#),
            ("process.info", r#"{"Pid":55}"#),
            ("system", "[]"),
            ("status", r#"{"arbitrary":1}"#),
            ("events", r#"{"log":"Application","count":1,"count":21}"#),
            ("events", r#"{"log":"System","count":101}"#),
            ("events", r#"{"log":"Security","count":1}"#),
        ] {
            assert!(parse(name, text, 11).is_err());
        }
        let mut ed = Diagnostic::default();
        for (i, &operation) in OPERATIONS.iter().enumerate() {
            ed.choose(i);
            assert!(
                parse(operation, &ed.arguments.text, 11).is_ok(),
                "{operation}"
            );
        }
    }

    #[test]
    fn wrapped_json_navigates_visual_rows_without_changing_the_document() {
        let json = r#"{"abc": "abc def ghi"}"#;
        let mut ed = Editor::new(json);
        ed.width = 7;
        ed.height = 2;
        ed.reflow(7);
        // Windows multiline TextBox with seven 10pt Consolas cells available.
        assert_eq!(ed.starts, [0, 8, 13, 17]);
        ed.key(VK_END, false, false, false);
        assert_eq!(ed.current(), (0, 8));
        ed.key(VK_DOWN, false, true, false);
        assert_eq!(ed.current(), (1, 5));
        assert_eq!(&ed.text[ed.selection()], "\"abc ");
        ed.key(VK_HOME, false, false, false);
        assert_eq!(ed.current(), (1, 0));
        ed.key(VK_NEXT, false, true, false);
        assert_eq!((ed.current(), ed.top), ((2, 0), 1));
        ed.key(VK_NEXT, false, true, false);
        assert_eq!(&ed.text[ed.selection()], "\"abc def ");
        ed.replace("\"été 🙂 ");
        assert_eq!(ed.text, r#"{"abc": "été 🙂 ghi"}"#);
        assert!(ed.starts.iter().all(|&i| ed.text.is_char_boundary(i)));
        ed.shortcut(std::ptr::null_mut(), VK_Z, true, false, false);
        assert_eq!(ed.text, json);
        assert_eq!(&ed.text[ed.selection()], "\"abc def ");
        ed.key(VK_PRIOR, false, false, false);
        assert_eq!((ed.current(), ed.top), ((2, 0), 1));
        ed.key(VK_PRIOR, false, false, false);
        assert_eq!(ed.current(), (1, 0));
        ed.set("0123456789\n\n0123456".into());
        ed.select(6, false);
        for expected in [(1, 3), (2, 0), (3, 0)] {
            ed.key(VK_DOWN, false, false, false);
            assert_eq!(ed.current(), expected);
        }
        assert_eq!(ed.left, 0);
    }

    #[test]
    fn diagnostic_editor_layout_and_hits_follow_the_font_at_each_dpi() {
        // In-memory GDI only. The reference advances and line heights come
        // from the original multiline Windows TextBox with a 10pt Consolas font.
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        assert!(!dc.is_null());
        let sample = "a".repeat(250);
        let mut ed = Editor::new(&sample);
        let bounds = Rect(20, 12, 250, 98);
        for (dpi, cell, height, columns) in [
            (96, 7, 15, 31),
            (120, 9, 20, 31),
            (144, 11, 23, 30),
            (168, 13, 27, 30),
            (192, 15, 32, 29),
        ] {
            let c = Canvas::new(dc, dpi, Palette::new(false));
            ed.draw(&c, bounds, true, false);
            assert_eq!(
                (ed.cell, ed.line, ed.width),
                (cell, height, columns),
                "DPI {dpi}"
            );
            assert_eq!(ed.starts[1], columns);
            ed.select(columns + 25, false);
            let caret = ed.field().caret;
            ed.click(caret.0, caret.1 + 2, false, false);
            assert_eq!(ed.current(), (1, 25));
            ed.draw(&c, Rect(20, 12, 124, 98), true, false);
            assert!(ed.starts[1] < columns && ed.left == 0);
            assert_eq!(ed.text, sample);
            let mut output = Editor::new(&sample);
            output.draw(&c, bounds, true, true);
            output.key(VK_END, false, false, true);
            assert_eq!(output.starts, [0]);
            assert!(output.left > 0);
        }
        unsafe { DeleteDC(dc) };
    }

    #[test]
    fn local_json_editing_respects_unicode_and_read_only_results() {
        let mut ed = Editor::new("été\n🙂x");
        ed.key(VK_END, true, false, false);
        ed.key(VK_LEFT, false, false, false);
        ed.key(VK_BACK, false, false, false);
        assert_eq!(ed.text, "été\nx");
        ed.key(VK_A, true, false, true);
        assert!(!ed.key(VK_DELETE, false, false, true));
        assert_eq!(&ed.text[ed.selection()], "été\nx");
        ed.replace("{}");
        assert_eq!(ed.text, "{}");
        ed.set("première ligne\nété 🙂".into());
        ed.key(VK_END, true, false, false);
        ed.key(VK_LEFT, true, true, false);
        assert_eq!(&ed.text[ed.selection()], "🙂");
        ed.key(VK_LEFT, false, false, false);
        assert_eq!(&ed.text[ed.caret..], "🙂");
        ed.key(VK_BACK, true, false, false);
        assert_eq!(ed.text, "première ligne\n🙂");
        ed.set("été 🙂\nbleu".into());
        ed.bounds = Rect(40, 20, 600, 200);
        ed.cell = 8;
        ed.line = 16;
        ed.height = 10;
        ed.width = 70;
        ed.click(52, 23, false, true);
        assert_eq!(&ed.text[ed.selection()], "été");
        ed.click(44, 23, false, false);
        ed.click(84, 23, true, false);
        assert_eq!(&ed.text[ed.selection()], "été 🙂");
        ed.replace("日本語");
        assert_eq!(ed.text, "日本語\nbleu");
        ed.shortcut(std::ptr::null_mut(), VK_Z, true, false, true);
        assert_eq!(ed.text, "日本語\nbleu");
        ed.shortcut(std::ptr::null_mut(), VK_Z, true, false, false);
        assert_eq!(&ed.text[ed.selection()], "été 🙂");
        assert_eq!(ed.starts.len(), 2);
    }
}
