//! Native Windows editing affordances for locally painted text fields.
use crate::{
    App,
    chat::PanelAction,
    diagnostics::ToolAction,
    draw::Rect,
    model::{Action, Page},
    preferences::Language,
};
use std::ptr::null;
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::{DataExchange::IsClipboardFormatAvailable, Ole::CF_UNICODETEXT},
    UI::{
        Input::{Ime::*, KeyboardAndMouse::*},
        WindowsAndMessaging::*,
    },
};

/// One reversible edit, like a Windows multiline EDIT. Keep adjacent typing
/// together. Replacing the whole control (including leaving Chat) drops it.
#[derive(Default)]
pub(crate) struct Undo {
    saved: Option<(String, usize, usize)>,
    typing: Option<usize>,
}

impl Undo {
    pub fn remember(&mut self, text: &str, caret: usize, anchor: usize, insert: &str) {
        let typing = caret == anchor && insert.chars().count() == 1 && insert != "\n";
        if !typing || self.typing != Some(caret) {
            self.saved = Some((text.to_owned(), caret, anchor));
        }
        self.typing = typing.then_some(caret + insert.len());
    }

    pub fn available(&self) -> bool {
        self.saved.is_some()
    }

    pub fn swap(&mut self, text: &mut String, caret: &mut usize, anchor: &mut usize) {
        if let Some((old, pos, start)) = &mut self.saved {
            std::mem::swap(text, old);
            std::mem::swap(caret, pos);
            std::mem::swap(anchor, start);
            self.typing = None;
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Field {
    pub caret: Rect,
    pub undo: bool,
    pub selected: usize,
    pub length: usize,
}

pub(crate) trait TextBox {
    fn field(&self) -> Field;
    fn shortcut(&mut self, hwnd: HWND, key: u16, ctrl: bool, shift: bool, read_only: bool) -> bool;
}

// Standard Windows EDIT shortcuts. Only local text fields call this helper.
pub(crate) fn edit_chord(key: u16, ctrl: bool, shift: bool) -> (u16, bool, bool) {
    match (key, ctrl, shift) {
        (VK_INSERT, true, false) => (VK_C, true, false),
        (VK_INSERT, false, true) => (VK_V, true, false),
        (VK_DELETE, false, true) => (VK_X, true, false),
        other => other,
    }
}

#[derive(Default)]
pub(crate) struct Bar {
    track: Rect,
    horizontal: bool,
    first: i32,
    size: i32,
    range: i32,
    pub page: i32,
    drag: Option<(i32, i32)>,
}

impl Bar {
    pub fn layout(
        &mut self,
        track: Rect,
        horizontal: bool,
        range: i32,
        page: i32,
        value: i32,
        min: i32,
    ) -> Rect {
        self.track = track;
        self.horizontal = horizontal;
        self.range = range.max(0);
        self.page = page.max(1);
        let length = if horizontal { track.2 } else { track.3 }.max(1);
        self.size = (i64::from(length) * i64::from(self.page)
            / (i64::from(self.range) + i64::from(self.page))) as i32;
        self.size = self.size.clamp(min.min(length), length);
        self.first = (i64::from(length - self.size) * i64::from(value.clamp(0, self.range))
            / i64::from(self.range.max(1))) as i32;
        if horizontal {
            Rect(track.0 + self.first, track.1, self.size, track.3)
        } else {
            Rect(track.0, track.1 + self.first, track.2, self.size)
        }
    }

    pub fn handle(&mut self, msg: u32, x: i32, y: i32, value: i32, enabled: bool) -> Option<i32> {
        let (point, length) = if self.horizontal {
            (x - self.track.0, self.track.2)
        } else {
            (y - self.track.1, self.track.3)
        };
        match msg {
            WM_LBUTTONDOWN if enabled && self.range > 0 && self.track.contains(x, y) => {
                let position = if point < self.first {
                    value.saturating_sub(self.page)
                } else if point >= self.first + self.size {
                    value.saturating_add(self.page)
                } else {
                    value
                }
                .clamp(0, self.range);
                self.drag = Some((point, position));
                Some(position)
            }
            WM_MOUSEMOVE | WM_LBUTTONUP if enabled => {
                let (at, start) = self.drag?;
                if msg == WM_LBUTTONUP {
                    self.drag = None;
                }
                let step = i64::from(point - at) * i64::from(self.range)
                    / i64::from((length - self.size).max(1));
                Some((i64::from(start) + step).clamp(0, i64::from(self.range)) as i32)
            }
            _ => {
                self.drag = None;
                None
            }
        }
    }
}

const KEYS: [u16; 6] = [VK_Z, VK_X, VK_C, VK_V, VK_DELETE, VK_A];
fn labels(language: Language) -> [&'static str; 6] {
    match language {
        Language::French => [
            "&Annuler",
            "Co&uper",
            "&Copier",
            "Co&ller",
            "&Supprimer",
            "&Sélectionner tout",
        ],
        Language::Spanish => [
            "&Deshacer",
            "Cor&tar",
            "&Copiar",
            "&Pegar",
            "&Eliminar",
            "&Seleccionar todo",
        ],
        _ => ["&Undo", "Cu&t", "&Copy", "&Paste", "&Delete", "Select &All"],
    }
}

impl Field {
    fn ime_forms(self, dpi: u32) -> (COMPOSITIONFORM, CANDIDATEFORM) {
        let caret = self.caret.scaled(dpi);
        let origin = POINT {
            x: caret.left,
            y: caret.top,
        };
        (
            COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: origin,
                rcArea: RECT::default(),
            },
            CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_EXCLUDE,
                ptCurrentPos: origin,
                rcArea: caret,
            },
        )
    }

    fn enabled(self, key: u16, read_only: bool, paste: bool) -> bool {
        match key {
            VK_Z => !read_only && self.undo,
            VK_X | VK_DELETE => !read_only && self.selected > 0,
            VK_C => self.selected > 0,
            VK_V => !read_only && paste,
            VK_A => self.selected < self.length,
            _ => false,
        }
    }

    fn popup(self, parent: HWND, point: POINT, language: Language, read_only: bool) -> Option<u16> {
        // Only check the advertised format. Read clipboard text exclusively
        // when Paste is explicitly chosen.
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return None;
            }
            let paste = !read_only && IsClipboardFormatAvailable(CF_UNICODETEXT as u32) != 0;
            for (key, label) in KEYS.into_iter().zip(labels(language)) {
                if matches!(key, VK_X | VK_A) {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                }
                let flags = if self.enabled(key, read_only, paste) {
                    MF_STRING
                } else {
                    MF_GRAYED
                };
                let wide: Vec<u16> = label.encode_utf16().chain([0]).collect();
                AppendMenuW(menu, flags, key as usize, wide.as_ptr());
            }
            let key = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                point.x,
                point.y,
                0,
                parent,
                null(),
            ) as u16;
            DestroyMenu(menu);
            self.enabled(key, read_only, paste).then_some(key)
        }
    }
}

impl App {
    pub(super) fn text_scrollbar(&mut self, msg: u32, x: i32, y: i32) -> bool {
        if !matches!(
            msg,
            WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_MOUSEMOVE
                | WM_CANCELMODE
                | WM_KILLFOCUS
                | WM_CAPTURECHANGED
                | WM_CLOSE
        ) {
            return false;
        }
        let v = &mut self.view;
        let chat = !v.modal && v.page == Page::Screen && v.chat.open && !v.chat.menu_open();
        let tools = !v.modal
            && v.page == Page::Diagnostics
            && v.viewer.tools
            && !v.diagnostics.operation().1;
        if !v.chat.scrollbar(msg, x, y, chat) && !v.diagnostics.scrollbar(msg, x, y, tools) {
            return false;
        }
        v.pressed = None;
        self.dirty = true;
        unsafe {
            if msg == WM_LBUTTONDOWN {
                SetCapture(self.hwnd);
            }
            if msg == WM_LBUTTONUP && GetCapture() == self.hwnd {
                ReleaseCapture();
            }
        }
        true
    }

    fn text_box(&mut self, action: Action) -> Option<&mut dyn TextBox> {
        let v = &mut self.view;
        if v.modal || v.status.ending || !v.areas.iter().any(|&(_, a)| a == action) {
            return None;
        }
        match (v.page, action) {
            (Page::Screen, Action::ChatPanel(PanelAction::Prompt)) => v.chat.text_box(),
            (Page::Diagnostics, Action::Diagnostic(a)) if v.viewer.tools => {
                v.diagnostics.text_box(a)
            }
            _ => None,
        }
    }

    pub(super) fn edit_menu(&mut self, lp: isize) -> bool {
        let keyboard = lp == -1;
        let mut point = POINT {
            x: lp as i16 as i32,
            y: (lp >> 16) as i16 as i32,
        };
        let mut client = point;
        let dpi = self.dpi as i32;
        let action = if keyboard {
            self.view.focus
        } else {
            if unsafe { ScreenToClient(self.hwnd, &mut client) } == 0 {
                return false;
            }
            self.view.hit(client.x * 96 / dpi, client.y * 96 / dpi)
        };
        let Some(action) = action else { return false };
        let Some(field) = self.text_box(action).map(|t| t.field()) else {
            return false;
        };
        let read_only = action == Action::Diagnostic(ToolAction::Result);
        if keyboard {
            let caret = field.caret.scaled(self.dpi);
            point = POINT {
                x: caret.left,
                y: caret.bottom,
            };
            if unsafe { ClientToScreen(self.hwnd, &mut point) } == 0 {
                return false;
            }
        } else if field.selected == 0 {
            let (x, y) = (client.x * 96 / dpi, client.y * 96 / dpi);
            match action {
                Action::Diagnostic(a) => {
                    self.tools_select(a, x, y, false, false);
                }
                Action::ChatPanel(PanelAction::Prompt) => {
                    self.view.chat.select_prompt(x, false, false);
                }
                _ => return false,
            }
        }
        self.view.focus = Some(action);
        self.dirty = true;
        let hwnd = self.hwnd;
        if let Some(key) = field.popup(hwnd, point, self.view.language, read_only)
            && let Some(control) = self.text_box(action)
        {
            control.shortcut(hwnd, key, key != VK_DELETE, false, read_only);
        }
        true
    }

    pub(super) fn position_ime(&mut self) -> bool {
        let Some(a) = self.view.focus else {
            return false;
        };
        if a == Action::Diagnostic(ToolAction::Result) {
            return false;
        }
        let Some(field) = self.text_box(a).map(|t| t.field()) else {
            return false;
        };
        let (composition, candidate) = field.ime_forms(self.dpi);
        // Leave composition and conversion to DefWindowProcW, which delivers
        // the committed Unicode text through our regular WM_CHAR path once.
        unsafe {
            let ime = ImmGetContext(self.hwnd);
            if !ime.is_null() {
                ImmSetCompositionWindow(ime, &composition);
                ImmSetCandidateWindow(ime, &candidate);
                ImmReleaseContext(self.hwnd, ime);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_insert_and_delete_shortcuts_use_the_existing_clipboard_commands() {
        assert_eq!(edit_chord(VK_INSERT, true, false), (VK_C, true, false));
        assert_eq!(edit_chord(VK_INSERT, false, true), (VK_V, true, false));
        assert_eq!(edit_chord(VK_DELETE, false, true), (VK_X, true, false));
        assert_eq!(edit_chord(VK_DELETE, true, false), (VK_DELETE, true, false));
    }

    #[test]
    fn ime_uses_scaled_local_caret_and_keeps_candidates_clear_of_text() {
        let field = Field {
            caret: Rect(120, 80, 1, 18),
            ..Default::default()
        };
        let (composition, candidate) = field.ime_forms(144);
        assert_eq!(
            (composition.ptCurrentPos.x, composition.ptCurrentPos.y),
            (180, 120)
        );
        assert_eq!(candidate.dwStyle, CFS_EXCLUDE);
        assert_eq!((candidate.rcArea.left, candidate.rcArea.bottom), (180, 147));
    }
    #[test]
    fn scrollbar_tracks_drag_pages_clamps_and_capture_loss() {
        let mut bar = Bar::default();
        assert_eq!(
            bar.layout(Rect(90, 0, 10, 100), false, 80, 20, 20, 10),
            Rect(90, 20, 10, 20)
        );
        assert_eq!(bar.handle(WM_LBUTTONDOWN, 95, 31, 20, true), Some(20));
        assert_eq!(bar.handle(WM_MOUSEMOVE, 86, 51, 20, true), Some(40));
        assert_eq!(bar.handle(WM_LBUTTONUP, 86, 152, 40, true), Some(80));
        bar.layout(Rect(0, 20, 100, 10), true, 80, 20, 20, 10);
        assert_eq!(bar.handle(WM_LBUTTONDOWN, 80, 25, 20, true), Some(40));
        assert_eq!(bar.handle(WM_CAPTURECHANGED, 0, 0, 40, true), None);
        assert_eq!(bar.handle(WM_MOUSEMOVE, 90, 25, 40, true), None);
    }
    #[test]
    fn menu_respects_selection_language_and_read_only_results() {
        let field = Field {
            length: 10,
            selected: 3,
            undo: true,
            ..Default::default()
        };
        let active = |read_only| KEYS.map(|k| field.enabled(k, read_only, true));
        assert_eq!(active(false), [true; 6]);
        assert_eq!(active(true), [false, false, true, false, false, true]);
        assert!(!field.enabled(VK_V, false, false));
        assert!(!Field::default().enabled(VK_DELETE, false, true));
        assert_eq!(labels(Language::French)[2], "&Copier");
        assert_eq!(labels(Language::Spanish)[3], "&Pegar");
    }
}
