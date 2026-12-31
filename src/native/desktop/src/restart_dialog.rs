//! The local controller must explicitly confirm each operation. Windows sign-in
//! and unlock stay on the remote PC's own Windows sign-in screen.
mod layout;
mod window;

use crate::preferences::Language;
use std::io;
use windows_sys::Win32::Foundation::HWND;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Restart,
    Shutdown,
}

struct Prompt {
    kind: Kind,
    machine: String,
    language: Language,
    dark: bool,
}

impl Prompt {
    fn text(&self, key: &'static str) -> &'static str {
        self.language.text(key)
    }

    fn title(&self) -> &'static str {
        match self.kind {
            Kind::Restart => self.text("RestartRemotePc"),
            Kind::Shutdown => self.text("ShutdownRemotePc"),
        }
    }
}

pub(super) fn confirm(
    owner: HWND,
    machine: &str,
    restart: bool,
    language: Language,
    dark: bool,
) -> io::Result<bool> {
    if (!owner.is_null() && !crate::dialog::on_current_thread(owner))
        || machine.trim().is_empty()
        || machine.len() > 256
        || machine.chars().any(char::is_control)
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let prompt = Prompt {
        kind: if restart {
            Kind::Restart
        } else {
            Kind::Shutdown
        },
        machine: machine.into(),
        language: language.resolved(),
        dark,
    };
    match window::show(owner, prompt) {
        1 => Ok(true),
        0 => Ok(false),
        _ => Err(io::Error::other("Power confirmation unavailable.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_notices_and_actions_stay_inside_the_scrollable_window() {
        use crate::draw::{Canvas, Palette};
        use layout::{CONFIRM, Layout, scale};
        use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};

        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        assert!(!dc.is_null());
        let canvas = unsafe { Canvas::from_hdc(dc, 96, Palette::new(true)) };
        for dpi in [96, 120, 144, 192] {
            let px = |n| scale(n, dpi);
            for language in [Language::English, Language::Spanish, Language::French] {
                for kind in [Kind::Shutdown, Kind::Restart] {
                    let p = Prompt {
                        kind,
                        machine: "PC-TEST".into(),
                        language,
                        dark: true,
                    };
                    let l = Layout::measure(&canvas, dpi, &p, (px(720), px(300)), px(17));
                    assert!(l.content > l.viewport());
                    assert!(l.item(CONFIRM).unwrap().bounds.1 >= l.height - l.footer);
                    for item in &l.items {
                        let b = item.bounds;
                        assert!(b.0 >= 0 && b.0 + b.2 <= l.width);
                        if !item.outer() {
                            assert!(b.1 + b.3 <= l.content);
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
}
