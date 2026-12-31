//! Adapt the existing layouts in physical pixels. Use the same Segoe UI
//! measurements for positioning, wrapping and drawing at each monitor's DPI.
use super::{Kind, Prompt};
use crate::draw::{Canvas, Color, Rect, WHITE};
use windows_sys::Win32::UI::WindowsAndMessaging::IDCANCEL;

pub(super) const CONFIRM: i32 = 101;
pub(super) const LABEL: i32 = 200;

pub(super) struct Item {
    pub id: i32,
    pub text: String,
    pub bounds: Rect,
    pub font: i32,
    pub bold: bool,
    pub ink: Color,
    pub fill: Color,
}

impl Item {
    pub fn outer(&self) -> bool {
        matches!(self.id, CONFIRM | IDCANCEL)
    }
}

#[derive(Default)]
pub(super) struct Layout {
    pub items: Vec<Item>,
    pub width: i32,
    pub footer: i32,
    pub height: i32,
    pub content: i32,
    pub notice: Option<Rect>,
    pub icon: Option<(Rect, &'static str, Color)>,
    pub background: Color,
    pub base: Color,
}

impl Layout {
    pub fn item(&self, id: i32) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn viewport(&self) -> i32 {
        self.height - self.footer
    }

    pub fn measure(c: &Canvas, dpi: u32, p: &Prompt, limit: (i32, i32), scrollbar: i32) -> Self {
        let px = |n| scale(n, dpi);
        let width = px(if p.kind == Kind::Restart { 630 } else { 570 }).min(limit.0);
        let mut layout = Self {
            width,
            footer: px(84),
            background: c.colors.surface,
            base: c.colors.text,
            ..Default::default()
        };
        let mut body = Body {
            layout: &mut layout,
            c,
            dpi,
            width: width - scrollbar,
            prompt: p,
        };
        let content = body.confirmation();
        let natural_height = content + layout.footer;
        layout.height = natural_height.min(limit.1);
        layout.content = content;
        let bottom = layout.height - layout.footer;
        let gap = px(12);
        let button_y = bottom + px(20);
        let height = px(44);
        let font = points(12.5, dpi);
        let pad = px(32) + (font * 3 + 2) / 5;
        let caption = p.text(if p.kind == Kind::Shutdown {
            "ShutdownPcAction"
        } else {
            "RestartPcAction"
        });
        let cancel = p.text("Cancel");
        let margin = px(30);
        let max_width = (width - 2 * margin - gap) / 2;
        let button_width = |text, minimum| {
            (c.measure(text, font, false, 0).0 + pad)
                .max(px(minimum))
                .min(max_width)
        };
        let primary = button_width(caption, 134);
        let secondary = button_width(cancel, 112);
        let x = width - margin - primary;
        layout.items.push(Item {
            id: IDCANCEL,
            text: cancel.into(),
            bounds: Rect(x - gap - secondary, button_y, secondary, height),
            font,
            bold: false,
            ink: layout.base,
            fill: if p.dark { c.colors.input } else { 0xedf2f5 },
        });
        layout.items.push(Item {
            id: CONFIRM,
            text: caption.into(),
            bounds: Rect(x, button_y, primary, height),
            font,
            bold: false,
            ink: WHITE,
            fill: match p.kind {
                Kind::Restart => 0x0099a5,
                Kind::Shutdown => 0xb83d49,
            },
        });
        layout
    }
}

pub(super) fn scale(n: i32, dpi: u32) -> i32 {
    (n as f64 * dpi as f64 / 96.).round_ties_even() as i32
}

fn points(pt: f64, dpi: u32) -> i32 {
    (pt * dpi as f64 / 72.).ceil() as i32
}

struct Body<'a> {
    layout: &'a mut Layout,
    c: &'a Canvas,
    dpi: u32,
    width: i32,
    prompt: &'a Prompt,
}

impl Body<'_> {
    fn label(&mut self, text: &str, bounds: Rect, pt: f64, bold: bool, ink: Color) -> i32 {
        let font = points(pt, self.dpi);
        let mut bounds = bounds;
        {
            let line = self.c.measure("M", font, bold, 0).1;
            let left = (line + 5) / 6;
            bounds.0 += left;
            bounds.2 -= left + (line + 3) / 4;
        }
        let measured = self.c.measure(text, font, bold, bounds.2).1;
        bounds.3 = bounds.3.max(measured);
        self.place_label(text, bounds, font, bold, ink);
        bounds.1 + bounds.3
    }

    fn place_label(&mut self, text: &str, bounds: Rect, font: i32, bold: bool, ink: Color) {
        let fill = match self.layout.notice {
            Some(_) if self.prompt.dark => self.c.colors.input,
            Some(_) => 0xf8fdfd,
            None => self.layout.background,
        };
        let id = LABEL + self.layout.items.len() as i32;
        self.layout.items.push(Item {
            id,
            text: text.into(),
            bounds,
            font,
            bold,
            ink,
            fill,
        });
    }

    fn confirmation(&mut self) -> i32 {
        let dpi = self.dpi;
        let px = |n| scale(n, dpi);
        let p = self.prompt;
        let t = |key| p.text(key);
        let restart = p.kind == Kind::Restart;
        let ink = if p.dark {
            self.c.colors.muted
        } else {
            0x4a5d6b
        };
        let pad = px(30);
        let width = self.width - 2 * pad;
        let x = pad + px(68);
        let w = width - px(68);
        self.layout.icon = Some((
            Rect(pad, px(47), px(42), px(42)),
            if restart { "Restart" } else { "Wake" },
            if restart { 0x0099a5 } else { 0xe7bc6a },
        ));
        let question = t(if restart {
            "RestartPcQuestion"
        } else {
            "ShutdownPcQuestion"
        })
        .replace("{0}", &p.machine);
        let mut y = self.label(
            &question,
            Rect(x, px(44), w, 0),
            19.5,
            true,
            self.layout.base,
        );
        let summary = if !restart {
            "PowerSessionEnds"
        } else {
            "PowerManualReturn"
        };
        y = self.label(t(summary), Rect(x, y + px(8), w, 0), 12.5, false, ink) + px(26);
        let start = y;
        self.layout.notice = Some(Rect(pad, start, width, 0));
        y = self.label(
            t("PowerCountdownNotice"),
            Rect(pad + px(20), y + px(16), width - px(40), 0),
            12.5,
            false,
            ink,
        );
        y = self.label(
            t("PowerUnsavedNotice"),
            Rect(pad + px(20), y + px(6), width - px(40), 0),
            12.5,
            false,
            ink,
        ) + px(16);
        let notice = Rect(pad, start, width, y - start);
        self.layout.notice = None;
        y += px(26);
        if !restart {
            y = self.label(
                t("PowerReconnectStops"),
                Rect(pad, y, width, 0),
                12.5,
                false,
                ink,
            );
        }
        self.layout.notice = Some(notice);
        y + px(32)
    }
}
