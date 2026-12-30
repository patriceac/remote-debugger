//! Search and review controls. The host keeps the underlying catalog entries,
//! verifies the candidate and handles every operation outside this DLL.
use super::*;
use windows_sys::Win32::UI::Controls::{EM_LIMITTEXT, EM_SETCUEBANNER};
pub(super) const QUERY_LABEL: usize = BASIC;
pub(super) const QUERY: usize = BASIC + 1;
pub(super) const SEARCH: usize = BASIC + 2;
pub(super) const RESULTS_LABEL: usize = BASIC + 3;
pub(super) const RESULTS: usize = BASIC + 4;
pub(super) const PACKAGE: usize = BASIC + 5;
pub(super) const PAIRS: usize = PACKAGE + 1;
pub(super) const VERIFIED: usize = PAIRS + 8;
pub(super) const FIND: u64 = 7;
pub(super) const CHANGED: u64 = 8;
pub(super) const BACK: u64 = 9;
const DOUBLE_CLICK: u64 = 10;
const MAX_QUERY: usize = 100;

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub(super) struct ResultRow {
    pub name: String,
    pub id: String,
    pub version: String,
}
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
struct Review {
    title: String,
    labels: [String; 4],
    values: [String; 4],
    verified: String,
    title_tip: String,
    publisher_tip: String,
    source_tip: String,
}
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub(super) struct Application {
    placeholder: String,
    pub secondary: String,
    pub rows: Vec<ResultRow>,
    index: i32,
    review: Option<Review>,
}

impl Application {
    pub fn valid(&self, d: &Display, ok: impl Fn(&str) -> bool) -> bool {
        let selected = self.index >= 0 && (self.index as usize) < self.rows.len();
        self.index >= -1
            && (self.index < 0 || selected)
            && self.rows.len() <= 32767
            && (!d.can_submit || selected || self.review.is_some())
            && !self.secondary.is_empty()
            && ok(&self.placeholder)
            && self
                .rows
                .iter()
                .all(|r| !r.name.is_empty() && ok(&r.name) && ok(&r.id) && ok(&r.version))
            && self.review.as_ref().is_none_or(|r| {
                !r.title.is_empty() && ok(&r.title_tip) && ok(&r.publisher_tip) && ok(&r.source_tip)
            })
    }
    pub fn caption<'a>(&'a self, i: usize, search: &'a str) -> &'a str {
        if matches!(i, QUERY_LABEL | SEARCH | RESULTS_LABEL) {
            return search;
        }
        let Some(r) = &self.review else { return "" };
        match i {
            PACKAGE => &r.title,
            VERIFIED => &r.verified,
            PAIRS..VERIFIED => {
                let offset = i - PAIRS;
                if offset.is_multiple_of(2) {
                    &r.labels[offset / 2]
                } else {
                    &r.values[offset / 2]
                }
            }
            _ => "",
        }
    }
}

impl Display {
    pub fn reviewing(&self) -> bool {
        self.add.as_ref().is_some_and(|a| a.review.is_some())
    }
    pub fn exists(&self, i: usize) -> bool {
        match i {
            HEADING..=VERSION => self.add.is_none(),
            BASIC..N => self.add.is_some(),
            _ => i < BASIC,
        }
    }
    pub fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        (0..HINT)
            .chain(BASIC..N)
            .chain(HINT..BASIC)
            .filter(|&i| self.exists(i))
    }
    pub fn visible(&self, i: usize) -> bool {
        self.exists(i)
            && match i {
                FIRST | SECOND | QUERY_LABEL..=RESULTS => !self.reviewing(),
                PACKAGE..=VERIFIED => self.reviewing(),
                _ => true,
            }
    }
    pub fn tooltips(&self) -> impl Iterator<Item = (usize, &str)> {
        let review = self.add.as_ref().and_then(|a| a.review.as_ref());
        [
            (TARGET, self.target.as_str()),
            (STATUS, self.detail.as_str()),
            (PACKAGE, review.map_or("", |r| &r.title_tip)),
            (PAIRS + 3, review.map_or("", |r| &r.publisher_tip)),
            (PAIRS + 5, review.map_or("", |r| &r.source_tip)),
        ]
        .into_iter()
        .take(if self.add.is_some() { 5 } else { 2 })
    }
}

pub(super) struct Edit {
    font: HFONT,
    pub dirty: Cell<bool>,
    pub deferred: Cell<u64>,
}
impl Edit {
    pub fn new(layout: paint::Layout) -> Option<Self> {
        let font = unsafe {
            CreateFontW(
                -layout.search_px(),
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
                w!("Segoe UI"),
            )
        };
        if font.is_null() {
            return None;
        }
        Some(Self {
            font,
            dirty: Cell::new(false),
            deferred: Cell::new(IDLE),
        })
    }
}
impl Drop for Edit {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.font);
        }
    }
}

impl Dialog {
    pub fn refresh_page(&self, a: &Application, previous: &Application, initial: bool) -> bool {
        let Some(edit) = self.edit.as_ref() else {
            return false;
        };
        let children = self.children.get();
        let query = children[QUERY];
        let results = children[RESULTS];
        unsafe {
            if initial {
                SendMessageW(query, WM_SETFONT, edit.font as usize, 0);
                SendMessageW(query, EM_LIMITTEXT, MAX_QUERY, 0);
                SendMessageW(
                    query,
                    EM_SETCUEBANNER,
                    0,
                    wide(&a.placeholder).as_ptr() as isize,
                );
                if SendMessageW(
                    results,
                    LB_SETITEMHEIGHT,
                    0,
                    self.layout.get().row_height() as isize,
                ) < 0
                {
                    return false;
                }
            }
            if initial || previous.rows != a.rows || edit.dirty.get() {
                SendMessageW(results, LB_RESETCONTENT, 0, 0);
                for (i, row) in a.rows.iter().enumerate() {
                    if SendMessageW(results, LB_ADDSTRING, 0, wide(&row.name).as_ptr() as isize)
                        != i as isize
                    {
                        return false;
                    }
                }
            }
            if a.index >= 0
                && SendMessageW(results, LB_SETCURSEL, a.index as usize, 0) != a.index as isize
            {
                return false;
            }
        }
        edit.dirty.set(false);
        true
    }
    // Never let an old selected row remain actionable for even one UI tick
    // after an edit. A search requested in that tick follows the clear event.
    pub fn application_command(&self, d: &Display, id: usize, notice: usize) -> bool {
        let Some(edit) = &self.edit else { return false };
        let Some(a) = &d.add else { return false };
        if d.busy || d.reviewing() {
            return false;
        }
        let children = self.children.get();
        if id == QUERY && notice == EN_CHANGE as usize {
            if self.pending.get() > CANCEL || self.pending.get() == IDLE {
                edit.dirty.set(true);
                edit.deferred.set(IDLE);
                self.pending.set(CHANGED);
                unsafe {
                    EnableWindow(children[PRIMARY], 0);
                    SendMessageW(children[RESULTS], LB_RESETCONTENT, 0, 0);
                }
            }
            return true;
        }
        if id == RESULTS {
            if !edit.dirty.get() && matches!(notice as u32, LBN_SELCHANGE | LBN_DBLCLK) {
                let index = unsafe { SendMessageW(children[RESULTS], LB_GETCURSEL, 0, 0) } as usize;
                if index < a.rows.len()
                    && (self.pending.get() == IDLE || self.pending.get() as u32 == PICK as u32)
                {
                    let code = if notice == LBN_DBLCLK as usize {
                        DOUBLE_CLICK
                    } else {
                        PICK
                    };
                    self.pending.set(code | ((index as u64) << 32));
                }
            }
            return true;
        }
        false
    }
    fn query(&self) -> Option<HWND> {
        let d = self.current.borrow().clone();
        let hwnd = self.children.get()[QUERY];
        (self.valid()
            && d.visible(QUERY)
            && !d.busy
            && self.pending.get() > FAILURE
            && self.pending.get() != CANCEL
            && unsafe {
                IsWindowVisible(hwnd) != 0
                    && IsWindowEnabled(hwnd) != 0
                    && IsWindowEnabled(self.host) != 0
            })
        .then_some(hwnd)
    }
}

/// Return the length including the NUL, or zero. This export only reads the
/// native bounded search edit on its owning UI thread.
/// # Safety
/// Caller provides a writable buffer for exactly 101 UTF-16 code units.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_query(token: u64, out: *mut u16, size: u32) -> u32 {
    guard(|| {
        if out.is_null() || size as usize != MAX_QUERY + 1 {
            return 0;
        }
        let Some(hwnd) = lookup(token).and_then(|s| s.query()) else {
            return 0;
        };
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if !(0..=MAX_QUERY as i32).contains(&len)
                || GetWindowTextW(hwnd, out, size as i32) != len
            {
                return 0;
            }
            len as u32 + 1
        }
    })
}
#[unsafe(no_mangle)]
pub extern "system" fn rd_maintenance_focus_query(token: u64) -> u32 {
    guard(|| {
        let Some(s) = lookup(token) else { return 0 };
        let Some(h) = s.query() else { return 0 };
        unsafe {
            if GetActiveWindow() != s.host {
                return 0;
            }
            SetFocus(h);
            (GetFocus() == h) as u32
        }
    })
}
