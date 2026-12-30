//! Viewer-side read-only tools. Every request is bound to the active viewer
//! and desktop. No raw operation strings or JSON are sent to the receiver.
use crate::{
    App, Event,
    draw::*,
    model::{Action, Page, View},
    preferences::{Language, read_json},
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
    Win32::{Graphics::Gdi::*, UI::Input::KeyboardAndMouse::*},
    core::w,
};

const COLUMNS: [&str; 6] = ["pid", "name", "cpu", "ram", "responding", "window"];
const WIDTHS: [i32; 6] = [80, 240, 100, 110, 100, 300];
pub(super) const OPERATIONS: [&str; 11] = [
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

struct Table {
    rows: Vec<Process>,
    indices: Vec<usize>,
    columns: Vec<(usize, i32)>,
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
            Self::History => session.history(),
        }
    }
}

#[derive(Default)]
struct Editor {
    text: String,
    starts: Vec<usize>,
    caret: usize,
    anchor: usize,
    top: usize,
    left: usize,
    bounds: Rect,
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
        self.top = 0;
        self.left = 0;
        self.caret = 0;
        self.anchor = 0;
        self.reindex();
    }
    fn reindex(&mut self) {
        self.starts.clear();
        self.starts.push(0);
        self.starts
            .extend(self.text.match_indices('\n').map(|(i, _)| i + 1));
    }
    fn line_end(&self, row: usize) -> usize {
        self.starts.get(row + 1).map_or(self.text.len(), |i| i - 1)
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
            .saturating_sub(1);
        let start = self.starts.get(row).copied().unwrap_or_default();
        (row, self.text[start..self.caret].chars().count())
    }
    fn select(&mut self, end: usize, extend: bool) {
        self.caret = end;
        if !extend {
            self.anchor = end;
        }
        let (row, col) = self.current();
        self.top = self
            .top
            .min(row)
            .max((row + 1).saturating_sub(self.height.max(1)));
        self.left = self
            .left
            .min(col)
            .max((col + 1).saturating_sub(self.width.max(1)));
    }
    fn click(&mut self, x: i32, y: i32) {
        let row = self.top + ((y - self.bounds.1 - 3).max(0) / self.line.max(1)) as usize;
        let col = self.left
            + ((x - self.bounds.0 - 4 + self.cell / 2).max(0) / self.cell.max(1)) as usize;
        self.select(self.position(row, col), false);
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
        self.text.replace_range(selected, input);
        self.reindex();
        self.select(next, false);
    }
    fn key(&mut self, key: u16, ctrl: bool, shift: bool, read_only: bool) -> bool {
        let (row, col) = self.current();
        let prev = || {
            self.text[..self.caret]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i)
        };
        let next = || {
            self.caret
                + self.text[self.caret..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
        };
        let new = match key {
            VK_A if ctrl => {
                self.anchor = 0;
                self.select(self.text.len(), true);
                return true;
            }
            VK_HOME if ctrl => 0,
            VK_END if ctrl => self.text.len(),
            VK_HOME => self.starts.get(row).copied().unwrap_or(0),
            VK_END => self.line_end(row),
            VK_LEFT => prev(),
            VK_RIGHT => next(),
            VK_UP | VK_PRIOR => self.position(
                row.saturating_sub(if key == VK_UP { 1 } else { self.height }),
                col,
            ),
            VK_DOWN | VK_NEXT => {
                self.position(row + if key == VK_DOWN { 1 } else { self.height }, col)
            }
            VK_BACK | VK_DELETE if !read_only => {
                if self.caret == self.anchor {
                    self.anchor = if key == VK_BACK { prev() } else { next() };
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
        let size = if read_only { 12 } else { 13 };
        self.line = if read_only { 15 } else { 16 };
        self.height = ((b.3 - 6) / self.line).max(1) as usize;
        self.top = self.top.min(self.starts.len().saturating_sub(self.height));
        let inner = Rect(b.0 + 4, b.1 + 3, b.2 - 20, b.3 - 6);
        let save = c.clip(inner);
        // SAFETY: offscreen drawing uses the UI-owned DC. Restore the selected
        // font and clip before releasing the temporary Consolas font.
        unsafe {
            let font = CreateFontW(
                -c.scale(size),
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
            self.cell =
                ((metric.tmAveCharWidth * 96 + c.dpi as i32 / 2) / c.dpi.max(1) as i32).max(1);
            self.width = (inner.2 / self.cell).max(1) as usize;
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
                let y = inner.1 + (i - self.top) as i32 * self.line;
                let line = &self.text[start..end];
                let col = |pos: usize| line[..pos.clamp(start, end) - start].chars().count();
                if focused && selected.start < end && selected.end > start && !selected.is_empty() {
                    let left = col(selected.start).saturating_sub(self.left);
                    let right = col(selected.end).saturating_sub(self.left);
                    c.fill(
                        Rect(
                            inner.0 + left as i32 * self.cell,
                            y,
                            (right - left) as i32 * self.cell,
                            self.line,
                        ),
                        if p.dark { 0x345367 } else { 0xb3d9fc },
                    );
                }
                let text: String = line.chars().skip(self.left).take(self.width + 8).collect();
                let value = wide(&text);
                SetTextColor(c.dc, rgb(p.text));
                TextOutW(
                    c.dc,
                    c.scale(inner.0),
                    c.scale(y),
                    value.as_ptr(),
                    (value.len() - 1) as i32,
                );
                if let Some((r, col)) = caret
                    && r == i
                    && col >= self.left
                    && selected.is_empty()
                {
                    c.fill(
                        Rect(
                            inner.0 + (col - self.left) as i32 * self.cell,
                            y,
                            1,
                            self.line,
                        ),
                        p.text,
                    );
                }
            }
            SelectObject(c.dc, old);
            DeleteObject(font);
        }
        c.unclip(save);
        scroll_track(
            c,
            Rect(b.0 + b.2 - 15, b.1 + 1, 14, b.3 - 2),
            self.starts.len(),
            self.height,
            self.top,
        );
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
    opened: bool,
    pid: String,
    arguments: Editor,
    output: Editor,
    state: &'static str,
    completed: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
    click: Option<(i32, i32)>,
    high_surrogate: Option<u16>,
}
impl Default for Diagnostic {
    fn default() -> Self {
        Self {
            operation: 0,
            opened: false,
            pid: "0".into(),
            arguments: Editor::new("{}"),
            output: Editor::new(""),
            state: "ReadyToRun",
            completed: None,
            cancel: None,
            click: None,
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
    fn pid_enabled(&self) -> bool {
        matches!(OPERATIONS[self.operation], "process.info" | "windows")
    }
    fn choose(&mut self, i: usize) {
        let Some(&name) = OPERATIONS.get(i) else {
            return;
        };
        self.operation = i;
        self.opened = false;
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
    pub(super) fn operation(&self) -> (usize, bool) {
        (self.editor.operation, self.editor.opened)
    }
    pub(super) fn selected_process(&self) -> Option<u32> {
        self.table.selected
    }
    pub(super) fn visible_process_name(&self, pid: u32) -> Option<&str> {
        let t = &self.table;
        t.indices
            .iter()
            .skip(t.first)
            .take(t.visible + 1)
            .filter_map(|&i| t.rows.get(i))
            .find(|row| row.pid == pid && !row.name.is_empty())
            .map(|row| row.name.as_str())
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
        let headers = [
            "PID",
            lang.text("Application"),
            "CPU %",
            lang.text("RamMib"),
            lang.text("Responding"),
            lang.text("Window"),
        ];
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
        let clip = c.clip(list);
        let mut left = x - t.horizontal;
        c.fill(Rect(x, top + 25, width, 1), p.border);
        for &(i, cw) in &t.columns {
            let start = left.max(x);
            let end = (left + cw).min(x + width);
            if end > start {
                let area = Rect(start, top, end - start, 25);
                let action = Action::Diagnostic(A::Sort(i));
                self.areas.push((area, action));
                if self.pointer == Some(action) {
                    c.fill(area, p.input);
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
                    if matches!(i, 2 | 3) { RIGHT } else { LEFT },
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
            let missing = || "—".to_owned();
            let values = [
                row.pid.to_string(),
                if row.name.is_empty() {
                    lang.text("Unavailable").into()
                } else {
                    row.name.clone()
                },
                row.cpu_percent_total_machine
                    .map(|n| number(lang, n))
                    .unwrap_or_else(missing),
                row.working_set_bytes
                    .map(|n| number(lang, n as f64 / 1048576.))
                    .unwrap_or_else(missing),
                row.responding
                    .map(|v| lang.text(if v { "Yes" } else { "NotResponding" }).into())
                    .unwrap_or_else(missing),
                if row.window.trim().is_empty() {
                    missing()
                } else {
                    row.window.clone()
                },
            ];
            left = x - t.horizontal;
            for &(i, cw) in &t.columns {
                c.text(
                    Rect(left + 6, row_y, cw - 12, ROW),
                    &values[i],
                    14,
                    false,
                    p.text,
                    if matches!(i, 2 | 3) { RIGHT } else { LEFT },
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
            enabled,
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
            OPERATIONS[ed.operation],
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
        if ed.opened && enabled {
            let top = combo.1 + combo.3;
            let menu = Rect(combo.0, top, combo.2, OPERATIONS.len() as i32 * 22 + 2);
            c.fill(menu, p.border);
            c.fill(menu.inset(1, 1), p.surface);
            for (index, title) in OPERATIONS.iter().enumerate() {
                let r = Rect(menu.0 + 1, top + 1 + index as i32 * 22, menu.2 - 2, 22);
                let action = Action::Diagnostic(A::Choose(index));
                let selected = self.pointer == Some(action) || ed.operation == index;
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
        state.editor.opened = false;
        state.editor.click = None;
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

    pub fn tools_click(&mut self, x: i32, y: i32) {
        self.view.diagnostics.editor.click = Some((x, y));
    }

    pub fn tool_action(&mut self, a: ToolAction) {
        if self.view.modal || !self.view.viewer.tools || self.view.status.ending {
            return;
        }
        let state = &mut self.view.diagnostics;
        let table = &mut state.table;
        let editor = &mut state.editor;
        let click = editor.click.take();
        let open = editor.opened;
        editor.opened = false;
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
            A::Result | A::Arguments => {
                let field = if a == A::Result {
                    &mut editor.output
                } else {
                    &mut editor.arguments
                };
                if let Some((x, y)) = click {
                    field.click(x, y);
                }
            }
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
            A::Operations => editor.opened = !open,
            A::Choose(i) => {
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
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        if editor.opened || focus == Some(A::Operations) {
            match key {
                VK_ESCAPE | VK_TAB if editor.opened => {
                    editor.opened = false;
                    return key != VK_TAB;
                }
                VK_UP | VK_DOWN | VK_HOME | VK_END => {
                    let index = match key {
                        VK_HOME => 0,
                        VK_END => OPERATIONS.len() - 1,
                        VK_UP => editor.operation.saturating_sub(1),
                        _ => (editor.operation + 1).min(OPERATIONS.len() - 1),
                    };
                    let open = editor.opened;
                    editor.choose(index);
                    editor.opened = open;
                    return true;
                }
                _ => return false,
            }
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
        if ctrl && matches!(key, VK_C | VK_X) {
            let selected = &field.text[field.selection()];
            if !selected.is_empty()
                && crate::clipboard::write_text(self.hwnd, selected).is_ok()
                && !read_only
                && key == VK_X
            {
                field.replace("");
            }
            return true;
        }
        if ctrl && key == VK_V && !read_only {
            if let Ok(text) = crate::clipboard::read_text(self.hwnd)
                && !text.contains('\0')
            {
                field.replace(&text.replace("\r\n", "\n"));
            }
            return true;
        }
        field.key(key, ctrl, shift, read_only)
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
        if unsafe { GetKeyState(VK_CONTROL as i32) } < 0 {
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
    }
}
