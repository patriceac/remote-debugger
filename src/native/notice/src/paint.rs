use crate::{LIFETIME, Mode, Style};
use std::time::Duration;
use windows_sys::{
    Win32::{Foundation::RECT, Graphics::Gdi::*},
    core::w,
};

const TEXT: [[&str; 9]; 3] = include!(concat!(env!("OUT_DIR"), "/strings.rs"));
const ACCENT: u32 = 0x087f83;
pub const CLOSE: usize = 4;
pub const VIEW: usize = 5;
pub const END: usize = 6;
pub const COUNT: usize = 7;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
pub(super) fn color(rgb: u32) -> u32 {
    (rgb & 0x00ff00) | ((rgb & 0xff) << 16) | (rgb >> 16)
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bounds(pub i32, pub i32, pub i32, pub i32);
impl Bounds {
    pub fn scaled(self, dpi: u32) -> Self {
        // Forms scales the control location and the size independently.
        let px = |n: i32| (n as f64 * dpi as f64 / 96.).round_ties_even() as i32;
        Self(px(self.0), px(self.1), px(self.2), px(self.3))
    }
    pub fn rect(self) -> RECT {
        RECT {
            left: self.0,
            top: self.1,
            right: self.0 + self.2,
            bottom: self.1 + self.3,
        }
    }
}
pub fn dimensions(dpi: u32) -> Bounds {
    Bounds(0, 0, 440, 222).scaled(dpi)
}
pub fn bounds(index: usize, dpi: u32) -> Bounds {
    [
        Bounds(23, 21, 35, 35),
        Bounds(70, 25, 270, 20),
        Bounds(23, 69, 385, 32),
        Bounds(23, 106, 394, 40),
        Bounds(393, 18, 27, 27),
        Bounds(23, 163, 150, 40),
        Bounds(217, 163, 200, 40),
    ][index]
        .scaled(dpi)
}
pub fn name(index: usize, style: Style) -> &'static str {
    let strings = TEXT[style.language as usize];
    match index {
        0 => "RD",
        1 => "REMOTE DEBUGGER",
        2 | 3 if style.mode == Mode::Invitation => strings[index + 3],
        VIEW | END if style.mode == Mode::Invitation => strings[index + 2],
        _ => strings[index - 2],
    }
}
pub(super) fn fill(dc: HDC, r: RECT, c: u32, frame: bool) -> bool {
    if r.right <= r.left || r.bottom <= r.top {
        return true;
    }
    // SAFETY: the owner supplies a valid paint DC. The brush is not selected into it.
    unsafe {
        let brush = CreateSolidBrush(color(c));
        if brush.is_null() {
            return false;
        }
        let ok = if frame {
            FrameRect(dc, &r, brush)
        } else {
            FillRect(dc, &r, brush)
        };
        DeleteObject(brush);
        ok != 0
    }
}
pub fn progress(dpi: u32, elapsed: Duration) -> Bounds {
    let mut bar = Bounds(4, 218, 436, 4).scaled(dpi);
    let fraction = (1. - elapsed.as_secs_f64() / LIFETIME.as_secs_f64()).max(0.);
    bar.2 = ((dimensions(dpi).2 - bar.0) as f64 * fraction).round_ties_even() as i32;
    bar
}
pub fn background(dc: HDC, style: Style, dpi: u32, elapsed: Duration) -> bool {
    let r = dimensions(dpi).rect();
    fill(dc, r, if style.dark { 0x252525 } else { 0xffffff }, false)
        && fill(dc, r, if style.dark { 0x444444 } else { 0xd3d3d3 }, true)
        && fill(dc, Bounds(0, 0, 4, 222).scaled(dpi).rect(), ACCENT, false)
        && fill(
            dc,
            Bounds(23, 148, 394, 1).scaled(dpi).rect(),
            if style.dark { 0x444444 } else { 0xe4eaec },
            false,
        )
        && (style.mode == Mode::Details || fill(dc, progress(dpi, elapsed).rect(), ACCENT, false))
}

#[derive(Clone, Copy, Default)]
pub struct Interaction {
    pub hot: bool,
    pub down: bool,
    pub focus: bool,
}

pub fn control(dc: HDC, index: usize, style: Style, dpi: u32, r: RECT, state: Interaction) -> bool {
    let dark = style.dark;
    let background = match (index, dark, state.down, state.hot) {
        (0, ..) => ACCENT,
        (END, false, true, _) => 0xff3141,
        (END, false, ..) => 0xfff0f1,
        (END, true, true, _) => 0x191919,
        (END, true, false, true) => 0x333333,
        (END, true, ..) => 0x2b2b2b,
        (_, true, true, _) => 0x171717,
        (_, true, false, true) => 0x2d2d2d,
        (_, false, true, _) => 0x9d9d9d,
        (_, true, ..) => 0x252525,
        _ => 0xffffff,
    };
    if !fill(dc, r, background, false) {
        return false;
    }
    let foreground = if dark {
        [
            0xffffff, 0xadadad, 0xf0f0f0, 0xadadad, 0xadadad, 0xadadad, 0xf48a97,
        ]
    } else {
        [
            0xffffff, 0x5c737c, 0x183039, 0x5a7079, 0x637780, ACCENT, 0xb83d49,
        ]
    }[index];
    let points = [11, 9, 17, 10, 9, 9, 9][index];
    let text = if index == CLOSE {
        "×"
    } else {
        name(index, style)
    };
    let value = wide(text);
    // SAFETY: all GDI objects belong to this paint call. The selected font
    // and clipping region are restored before the font is released.
    unsafe {
        let saved = SaveDC(dc);
        if saved == 0 {
            return false;
        }
        let font = CreateFontW(
            -((points * dpi as i32 + 71) / 72),
            0,
            0,
            0,
            if index == 3 { 400 } else { 700 },
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            DEFAULT_QUALITY as u32,
            0,
            w!("Segoe UI"),
        );
        let mut ok = false;
        if !font.is_null() && !SelectObject(dc, font).is_null() {
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, color(foreground));
            let mut metric = TEXTMETRICW::default();
            if GetTextMetricsW(dc, &mut metric) != 0 {
                let mut line = r;
                let height = metric.tmHeight;
                line.left += (height + 5) / 6;
                line.right -= (height + 3) / 4;
                if index == 0 {
                    // A centered Label measures its line box before centering.
                    line.top += (line.bottom - line.top) / 2 - height / 2;
                    line.bottom = line.top + height;
                }
                let align = if index == 0 || index >= CLOSE {
                    DT_CENTER | DT_SINGLELINE | DT_VCENTER
                } else {
                    DT_LEFT | DT_WORDBREAK
                };
                ok = DrawTextW(
                    dc,
                    value.as_ptr(),
                    (value.len() - 1) as i32,
                    &mut line,
                    align | DT_NOPREFIX,
                ) != 0;
                if state.focus {
                    let mut focus = r;
                    focus.left += 2;
                    focus.top += 2;
                    focus.right -= 2;
                    focus.bottom -= 2;
                    DrawFocusRect(dc, &focus);
                }
            }
        }
        RestoreDC(dc, saved);
        if !font.is_null() {
            DeleteObject(font);
        }
        ok
    }
}
