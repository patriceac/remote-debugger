//! The same Segoe UI text, paths and glyphs as the native desktop.
use super::{Clock, Language, Options, Progress};
use rd_desktop::draw::{CENTER, Canvas, LEFT, RIGHT, Rect, Shape, WRAP};
use windows_sys::Win32::{
    Graphics::Gdi::DrawFocusRect,
    UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED},
};

const CANVAS: u32 = 0x1f2329;
const CAPTION: u32 = 0x121823;
const CARD: u32 = 0x1f2a36;
const ACTIVE: u32 = 0x2c3c4f;
const INK: u32 = 0xf2f4f7;
const MUTED: u32 = 0xd8d9dd;
const BLUE: u32 = 0x55c6fb;
const ROWS: [i32; 6] = [149, 182, 214, 245, 275, 307];

pub(super) fn restart(c: &Canvas, lang: Language, p: Progress, note: &str, now: i64) {
    c.fill(Rect(0, 0, 596, 420), CANVAS);
    c.fill(Rect(0, 0, 596, 29), CAPTION);
    c.fill(Rect(0, 29, 596, 1), 0x42474e);
    c.fill(Rect(0, 361, 596, 1), 0x42474e);
    c.glyph(Rect(9, 6, 18, 18), "Computer", INK);
    c.text(
        Rect(34, 0, 400, 29),
        lang.text("RestartRemotePc"),
        14,
        false,
        INK,
        LEFT,
    );
    Shape::new(c, 0, 0, 1., 0x607183, 1.).round([14.5, 42., 567., 55.], 7., Some(CARD), true);
    let heading = match p.stage {
        0 => "PreparingPowerOperation",
        1 => "RestartingIn",
        6 => "RestartDesktopReady",
        _ => "RestartReconnectClock",
    };
    c.text(
        Rect(32, 46, 398, 32),
        lang.text(heading),
        18,
        true,
        INK,
        LEFT,
    );
    c.text(
        Rect(410, 42, 156, 38),
        &p.clock_text(now, true, lang),
        27,
        true,
        BLUE,
        RIGHT,
    );
    let fill = |width: f32, color| {
        Shape::new(c, 0, 0, 1., color, 1.).round([31., 79.5, width, 7.], 3.5, Some(color), false)
    };
    fill(534., 0x2b4762);
    let portion = p.fraction(now);
    if portion > 0. {
        fill(534. * portion, BLUE);
    }
    let note_size = (12..=14)
        .rev()
        .find(|&font| c.measure(note, font, false, 0).0 <= 552)
        .unwrap_or(12);
    c.text(Rect(22, 102, 552, 28), note, note_size, false, MUTED, LEFT);
    if let Some(y) = ROWS.get(p.stage) {
        Shape::new(c, 0, 0, 1., ACTIVE, 1.).round(
            [14., *y as f32 - 14.5, 568., 29.],
            5.,
            Some(ACTIVE),
            false,
        );
    }
    Shape::new(c, 0, 0, 1., 0x929497, 1.15).line(35., 149., 35., 307.);
    let labels = [
        "PreparingPowerOperation",
        "RestartRequestAccepted",
        "WaitingForRemotePc",
        "WindowsSignIn",
        "RestoringSupport",
        "RestartDesktopReady",
    ];
    for (i, y) in ROWS.into_iter().enumerate() {
        if i < p.stage {
            c.glyph(Rect(27, y - 8, 17, 17), "CheckCircle", 0x37aff6);
        } else if i == p.stage {
            let g = Shape::new(c, 35, y, 1., BLUE, 1.65);
            g.disc([-8.5, -8.5, 17., 17.], ACTIVE);
            g.ellipse(-8.5, -8.5, 17., 17.);
            g.disc([-3.7, -3.7, 7.4, 7.4], BLUE);
        } else {
            let g = Shape::new(c, 35, y, 1., 0xbbbdc1, 1.35);
            g.disc([-5.7, -5.7, 11.4, 11.4], CANVAS);
            g.ellipse(-5.7, -5.7, 11.4, 11.4);
        }
        c.text(
            Rect(57, y - 13, 515, 24),
            lang.text(labels[i]),
            14,
            i == p.stage,
            if i <= p.stage { INK } else { MUTED },
            LEFT,
        );
    }
    c.text(
        Rect(59, 311, 514, 20),
        lang.text("RestartDesktopVerification"),
        12,
        false,
        MUTED,
        LEFT,
    );
    Shape::new(c, 0, 0, 1., 0x4a5768, 1.).round([0.5, 0.5, 595., 419.], 8.5, None, true);
}

// The original shutdown window stacks its controls in client pixels, with
// the line height, control spacing and button size determined by the font.
#[derive(Clone, Copy, Default)]
pub(super) struct Shutdown {
    pub bar: Rect,
    pub button: Rect,
    pub font: i32,
    bounds: Rect,
    note: Rect,
    steps: Rect,
    status: Rect,
    clock: Rect,
}

impl Shutdown {
    pub fn measure(
        c: &Canvas,
        dpi: u32,
        bounds: Rect,
        note: &str,
        message: &str,
        button: &str,
    ) -> Self {
        let font = (10 * dpi).div_ceil(72) as i32;
        let width = (bounds.2 - 54).clamp(1, 530);
        let (button_width, line) = c.measure(button, font, false, 0);
        let note = Rect(
            24,
            20,
            width,
            c.measure(note, font, false, width).1.max(line),
        );
        let steps = Rect(27, note.1 + note.3 + 16, width, line);
        let bar = Rect(23, steps.1 + 2 * line + 3, width, 8);
        let status = Rect(
            27,
            bar.1 + bar.3 + 3,
            width,
            c.measure(message, font, false, width).1.max(line),
        );
        let clock = Rect(27, status.1 + status.3, width, line);
        let button = Rect(
            20,
            clock.1 + line + 15,
            (button_width + 20).clamp(75, 460),
            line + 12,
        );
        Self {
            bar,
            button,
            font,
            bounds,
            note,
            steps,
            status,
            clock,
        }
    }

    pub fn draw(
        self,
        c: &Canvas,
        lang: Language,
        p: Progress,
        options: &Options,
        message: &str,
        now: i64,
    ) {
        let ink = c.colors.text;
        c.fill(
            self.bounds,
            if options.dark {
                c.colors.input
            } else {
                0xf0f0f0
            },
        );
        c.text(self.note, &options.expectation, self.font, false, ink, WRAP);
        let mut step = self.steps;
        for (i, key) in ["PreparingPowerOperation", "ShutdownCountdown"]
            .into_iter()
            .enumerate()
        {
            let marker = if i < p.stage {
                "✓  "
            } else if i == p.stage {
                "›  "
            } else {
                "    "
            };
            c.text(
                step,
                &format!("{marker}{}", lang.text(key)),
                self.font,
                false,
                ink,
                LEFT,
            );
            step.1 += step.3;
        }
        c.text(self.status, message, self.font, false, ink, WRAP);
        if p.clock != Clock::Finished {
            c.text(
                self.clock,
                &p.clock_text(now, false, lang),
                self.font,
                false,
                ink,
                LEFT,
            );
        }
    }
}

pub(super) fn button(
    c: &Canvas,
    draw: &DRAWITEMSTRUCT,
    caption: bool,
    shutdown: Option<Shutdown>,
    hover: bool,
    text: &str,
) {
    let restart = shutdown.is_none();
    let b = draw.rcItem;
    let scale = 96. / c.dpi as f32;
    let w = (b.right - b.left) as f32 * scale;
    let h = (b.bottom - b.top) as f32 * scale;
    let area = Rect(0, 0, w.round() as i32, h.round() as i32);
    let pressed = draw.itemState & ODS_SELECTED != 0;
    let disabled = draw.itemState & ODS_DISABLED != 0;
    let (background, ink, border) = if restart {
        let fill = if pressed {
            CARD
        } else if hover && !disabled {
            ACTIVE
        } else if caption {
            CAPTION
        } else {
            CANVAS
        };
        let color = if disabled { MUTED } else { INK };
        (fill, color, color)
    } else {
        let fill = if (pressed || hover) && !disabled {
            if c.colors.dark {
                c.colors.selected
            } else {
                0xe5f1fb
            }
        } else if c.colors.dark {
            c.colors.input
        } else {
            c.colors.surface
        };
        (
            fill,
            if disabled {
                c.colors.muted
            } else {
                c.colors.text
            },
            if c.colors.dark {
                c.colors.text
            } else {
                c.colors.border
            },
        )
    };
    c.fill(Rect(0, 0, area.2 + 1, area.3 + 1), background);
    if caption {
        c.glyph(
            Rect((area.2 - 14) / 2, (area.3 - 14) / 2, 14, 14),
            "Close",
            MUTED,
        );
    } else {
        Shape::new(c, 0, 0, 1., border, 1.25).round([0.6, 0.6, w - 1.2, h - 1.2], 2.5, None, true);
        c.text(
            area,
            text,
            shutdown.map_or(14, |layout| layout.font),
            false,
            ink,
            CENTER,
        );
        if draw.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
            unsafe {
                DrawFocusRect(c.dc, &area.inset(4, 4).scaled(c.dpi));
            }
        }
    }
}
