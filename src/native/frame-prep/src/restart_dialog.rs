//! Controller-only restart and power confirmation dialogs. Rust owns the modal
//! windows, layout and choices. The existing masked field is lent as a panel,
//! so neither its text nor an account credential is part of the dialog ABI.
mod layout;
mod window;

use rd_desktop::preferences::Language;
use serde::Deserialize;
use windows_sys::Win32::Foundation::HWND;

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Kind {
    Attended,
    Restart,
    Shutdown,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prompt {
    kind: Kind,
    machine: String,
    local: String,
    saved_pin: Option<bool>,
    account: String,
    available: bool,
    automatic: bool,
    language: String,
    dark: bool,
}

impl Prompt {
    fn valid(&self) -> bool {
        !self.machine.trim().is_empty()
            && ![&self.machine, &self.local, &self.account]
                .iter()
                .any(|s| s.contains('\0') || s.len() > 2048)
            && (self.kind == Kind::Restart || !self.available)
            && (self.kind == Kind::Attended || self.saved_pin.is_none())
    }

    fn text(&self, key: &'static str) -> &'static str {
        Language::from_code(&self.language).text(key)
    }

    fn title(&self) -> &'static str {
        match self.kind {
            Kind::Attended => "Remote Debugger",
            Kind::Restart => self.text("RestartRemotePc"),
            Kind::Shutdown => self.text("ShutdownRemotePc"),
        }
    }
}

#[derive(Clone, Copy)]
struct State {
    expanded: bool,
    pin: bool,
    filled: bool,
}

impl State {
    fn new(p: &Prompt) -> Self {
        Self {
            expanded: p.kind == Kind::Attended && p.saved_pin.is_none(),
            pin: p.saved_pin == Some(true),
            filled: false,
        }
    }

    fn toggle(&mut self, p: &Prompt) {
        if p.kind == Kind::Attended || p.available {
            self.expanded = !self.expanded;
            self.pin = p.saved_pin == Some(true);
            self.filled = false;
        }
    }

    fn label(self, p: &Prompt) -> &'static str {
        p.text(match (p.kind, p.saved_pin, self.pin) {
            (Kind::Attended, Some(_), true) => "AttendedNewPinLabel",
            (Kind::Attended, Some(_), false) => "AttendedNewPasswordLabel",
            (Kind::Attended, None, true) => "AttendedPinLabel",
            (Kind::Attended, None, false) => "AttendedPasswordLabel",
            _ => "WindowsPasswordForOneRestart",
        })
    }

    fn outcome(self, p: &Prompt) -> &'static str {
        p.text(if p.saved_pin.is_some() || self.expanded && self.filled {
            "AttendedAutomaticResult"
        } else {
            "AttendedLockedResult"
        })
    }

    // Only the explicit primary button may return a positive result.
    fn choice(self, p: &Prompt) -> isize {
        match p.kind {
            Kind::Attended if self.expanded => {
                if self.pin {
                    3
                } else {
                    2
                }
            }
            Kind::Restart if self.expanded && p.available => 4,
            _ => 1,
        }
    }
}

type Editor = extern "system" fn(HWND, i32, *const u16) -> i32;

/// # Safety
/// Caller owns the windows, metadata and editor callback for this synchronous
/// call on their shared UI thread. The panel is returned before the dialog exits.
#[unsafe(no_mangle)]
unsafe extern "system" fn rd_power_prompt(
    owner: HWND,
    panel: HWND,
    input: *const u8,
    length: usize,
    editor: Option<Editor>,
) -> i32 {
    let Some(editor) = editor else { return -1 };
    if owner == panel
        || !crate::dialog::on_current_thread(owner)
        || !crate::dialog::on_current_thread(panel)
        || !(1..=16_384).contains(&length)
    {
        return -1;
    }
    let Some(prompt) = (unsafe { crate::identity::bytes(input, length) })
        .and_then(|b| serde_json::from_slice::<Prompt>(b).ok())
        .filter(Prompt::valid)
    else {
        return -1;
    };
    window::show(owner, panel, prompt, editor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(kind: Kind) -> Prompt {
        Prompt {
            kind,
            machine: "PC-TEST".into(),
            local: "CONTROLLER".into(),
            saved_pin: None,
            account: "PC-TEST\\User".into(),
            available: false,
            automatic: false,
            language: "en".into(),
            dark: true,
        }
    }

    #[test]
    fn closing_the_editor_discards_the_draft_and_restores_the_original_method() {
        let mut p = prompt(Kind::Attended);
        for saved in [None, Some(true), Some(false)] {
            p.saved_pin = saved;
            let mut s = State::new(&p);
            assert_eq!(s.expanded, saved.is_none());
            if !s.expanded {
                s.toggle(&p);
            }
            s.pin = !s.pin;
            s.filled = true;
            assert_eq!(s.outcome(&p), p.text("AttendedAutomaticResult"));
            s.toggle(&p);
            assert!(!s.expanded && !s.filled);
            assert_eq!(s.choice(&p), 1);
            assert_eq!(s.pin, saved == Some(true));
            assert_eq!(
                s.outcome(&p) == p.text("AttendedAutomaticResult"),
                saved.is_some()
            );
        }
    }

    #[test]
    fn localized_editor_and_actions_stay_inside_the_scrollable_window() {
        use layout::{CONFIRM, Layout, scale};
        use rd_desktop::draw::{Canvas, Palette};
        use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};

        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        assert!(!dc.is_null());
        let canvas = unsafe { Canvas::from_hdc(dc, 96, Palette::new(true)) };
        for dpi in [96, 120, 144, 192] {
            let px = |n| scale(n, dpi);
            for language in ["en", "es", "fr"] {
                for kind in [Kind::Attended, Kind::Restart] {
                    let mut p = prompt(kind);
                    p.language = language.into();
                    p.available = kind == Kind::Restart;
                    let mut s = State::new(&p);
                    if !s.expanded {
                        s.toggle(&p);
                    }
                    let l = Layout::measure(&canvas, dpi, &p, s, (px(720), px(320)), px(17));
                    assert!(l.content > l.viewport());
                    let field = l.field.unwrap();
                    assert!(field.1 + field.3 <= l.content && field.2 > 0);
                    assert!(l.item(CONFIRM).unwrap().bounds.1 >= l.height - l.footer);
                    for item in &l.items {
                        let b = item.bounds;
                        assert!(b.0 >= 0 && b.0 + b.2 <= l.width);
                        if !item.outer() {
                            assert!(l.rules.iter().all(|r| b.1 > r.1 || b.1 + b.3 <= r.1));
                        }
                    }
                }
            }
        }
        drop(canvas);
        unsafe {
            DeleteDC(dc);
        }
    }

    #[test]
    fn shutdown_and_unavailable_options_never_expand() {
        for kind in [Kind::Shutdown, Kind::Restart] {
            let p = prompt(kind);
            let mut s = State::new(&p);
            s.toggle(&p);
            assert!(!s.expanded);
            assert_eq!(s.choice(&p), 1);
        }
        let mut p = prompt(Kind::Restart);
        p.available = true;
        let mut s = State::new(&p);
        assert_eq!(s.choice(&p), 1);
        s.toggle(&p);
        assert_eq!(s.choice(&p), 4);
        s.toggle(&p);
        assert_eq!(s.choice(&p), 1);
    }
}
