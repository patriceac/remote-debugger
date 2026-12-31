//! Adapt the existing layouts in physical pixels. Use the same Segoe UI
//! measurements for positioning, wrapping and drawing at each monitor's DPI.
use super::{Kind, Prompt, State};
use rd_desktop::draw::{Canvas, Color, Rect, WHITE};
use windows_sys::Win32::UI::WindowsAndMessaging::IDCANCEL;

pub(super) const CONFIRM: i32 = 101;
pub(super) const CLOSE: i32 = 102;
pub(super) const CHANGE: i32 = 103;
pub(super) const PIN: i32 = 104;
pub(super) const PASSWORD: i32 = 105;
pub(super) const ONCE: i32 = 106;
pub(super) const LABEL: i32 = 200;
pub(super) const TEAL: Color = 0x007c82;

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
        matches!(self.id, CONFIRM | CLOSE | IDCANCEL)
    }
}

#[derive(Default)]
pub(super) struct Layout {
    pub items: Vec<Item>,
    pub width: i32,
    pub top: i32,
    pub footer: i32,
    pub height: i32,
    pub content: i32,
    pub field: Option<Rect>,
    pub rules: Vec<Rect>,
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
        self.height - self.top - self.footer
    }

    pub fn measure(
        c: &Canvas,
        dpi: u32,
        p: &Prompt,
        s: State,
        limit: (i32, i32),
        scrollbar: i32,
    ) -> Self {
        let px = |n| scale(n, dpi);
        let attended = p.kind == Kind::Attended;
        let width = px(match p.kind {
            Kind::Attended => 525,
            Kind::Restart => 630,
            Kind::Shutdown => 570,
        })
        .min(limit.0);
        let mut layout = Self {
            width,
            top: if attended { px(32) } else { 0 },
            footer: px(if attended { 64 } else { 84 }),
            background: if attended {
                c.colors.canvas
            } else {
                c.colors.surface
            },
            base: if attended && !p.dark {
                0x141f2a
            } else {
                c.colors.text
            },
            ..Default::default()
        };
        let inset = if attended { 2 } else { 0 };
        let body_width = width - inset - scrollbar;
        let mut body = Body {
            layout: &mut layout,
            c,
            dpi,
            width: body_width,
            prompt: p,
        };
        let content = if attended {
            body.attended(s)
        } else {
            body.confirmation(s)
        };
        let natural_height = content + layout.top + layout.footer;
        layout.height = natural_height.min(limit.1);
        layout.content = content;
        let bottom = layout.height - layout.footer;
        let gap = px(if attended { 6 } else { 12 });
        let button_y = bottom + px(if attended { 14 } else { 20 });
        let height = px(if attended { 34 } else { 44 });
        let font = points(if attended { 11.5 } else { 12.5 }, dpi);
        let pad = px(if attended { 16 } else { 32 }) + (font * 3 + 2) / 5;
        let caption = p.text(if p.kind == Kind::Shutdown {
            "ShutdownPcAction"
        } else {
            "RestartPcAction"
        });
        let cancel = p.text("Cancel");
        let margin = px(if attended { 14 } else { 30 });
        let max_width = (width - 2 * margin - gap) / 2;
        let button_width = |text, minimum| {
            (c.measure(text, font, false, 0).0 + pad)
                .max(px(minimum))
                .min(max_width)
        };
        let primary = button_width(caption, if attended { 108 } else { 134 });
        let secondary = button_width(cancel, if attended { 101 } else { 112 });
        let x = width - margin - primary;
        layout.items.push(Item {
            id: IDCANCEL,
            text: cancel.into(),
            bounds: Rect(x - gap - secondary, button_y, secondary, height),
            font,
            bold: false,
            ink: layout.base,
            fill: if attended {
                c.colors.surface
            } else if p.dark {
                c.colors.input
            } else {
                0xedf2f5
            },
        });
        layout.items.push(Item {
            id: CONFIRM,
            text: caption.into(),
            bounds: Rect(x, button_y, primary, height),
            font,
            bold: false,
            ink: WHITE,
            fill: match p.kind {
                Kind::Attended => TEAL,
                Kind::Restart => 0x0099a5,
                Kind::Shutdown => 0xb83d49,
            },
        });
        if attended {
            layout.items.push(Item {
                id: CLOSE,
                text: p.text("Close").into(),
                bounds: Rect(width - px(35), 2, px(32), layout.top - 2),
                font: points(10.5, dpi),
                bold: false,
                ink: layout.base,
                fill: if p.dark { 0x151e30 } else { 0xe8eef6 },
            });
        }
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
    fn control(&mut self, id: i32, text: &str, bounds: Rect, pt: f64) {
        self.layout.items.push(Item {
            id,
            text: text.into(),
            bounds,
            font: points(pt, self.dpi),
            bold: false,
            ink: self.layout.base,
            fill: self.layout.background,
        });
    }

    fn label(&mut self, text: &str, bounds: Rect, pt: f64, bold: bool, ink: Color) -> i32 {
        let font = points(pt, self.dpi);
        // The confirmation labels used TextRenderer's default glyph overhang.
        // The attended editor uses the edge of the glyph as its left margin.
        let mut bounds = bounds;
        if self.prompt.kind != Kind::Attended {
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

    fn attended(&mut self, s: State) -> i32 {
        let dpi = self.dpi;
        let px = |n| scale(n, dpi);
        let p = self.prompt;
        let t = |key| p.text(key);
        let ink = self.layout.base;
        let left = px(22);
        let right = self.width - px(20);
        let width = right - left;
        let title = t("AttendedRestartTitle").replace("{0}", &p.machine);
        let mut y = self.label(&title, Rect(left, px(12), width, px(35)), 20., true, ink) + px(9);
        let saved = t(match p.saved_pin {
            Some(true) => "AttendedSavedPin",
            Some(false) => "AttendedSavedPassword",
            None => "AttendedNoSavedSignIn",
        })
        .replace("{0}", &p.local);
        let inset = if p.saved_pin.is_some() { px(31) } else { 0 };
        let bottom = self.label(
            &saved,
            Rect(left + inset, y, width - inset, px(26)),
            12.5,
            true,
            ink,
        );
        if p.saved_pin.is_some() {
            self.layout.icon = Some((
                Rect(left, y + (bottom - y - px(21)) / 2, px(21), px(21)),
                "CheckCircle",
                TEAL,
            ));
        }
        y = self.label(
            t("AttendedAfterRestart"),
            Rect(left, bottom + px(11), width, px(28)),
            13.,
            true,
            ink,
        ) + px(6);
        let result = left + width / 2 + px(5);
        let x = left + px(3);
        for (condition, outcome) in [
            (t("AttendedPreviouslyUnlocked"), s.outcome(p)),
            (t("AttendedPreviouslyLocked"), t("AttendedLockedResult")),
        ] {
            let w = result - x - px(8);
            let font = points(11., dpi);
            let row = px(31)
                .max(self.c.measure(condition, font, true, w).1)
                .max(self.c.measure(outcome, font, false, right - result).1);
            self.layout.rules.push(Rect(left, y, width, 1));
            self.place_label(condition, Rect(x, y + 1, w, row - 1), font, true, ink);
            self.place_label(
                outcome,
                Rect(result, y + 1, right - result, row - 1),
                font,
                false,
                ink,
            );
            y += row;
        }
        self.layout.rules.push(Rect(left, y, width, 1));
        let change = t(if p.saved_pin.is_some() {
            "AttendedChangeSavedSignIn"
        } else {
            "AttendedAddSavedSignIn"
        });
        let w = (self.c.measure(change, points(11., dpi), false, 0).0 + px(22)).min(width);
        self.control(
            CHANGE,
            change,
            Rect(left - px(5), y + px(10), w, px(29)),
            11.,
        );
        y += px(10) + px(29);
        if !s.expanded {
            return y + px(16);
        }
        let x = left + px(2);
        y = self.label(
            t("AttendedMethod"),
            Rect(x, y + px(7), width, px(26)),
            11.,
            false,
            ink,
        ) + px(2);
        let pin = t("AttendedPin");
        let split = px(86).max(self.c.measure(pin, points(11., dpi), false, 0).0 + px(34));
        self.control(PIN, pin, Rect(x, y, split - px(4), px(23)), 11.);
        self.control(
            PASSWORD,
            t("AttendedPassword"),
            Rect(x + split, y, width - split, px(23)),
            11.,
        );
        y = self.label(
            s.label(p),
            Rect(x, y + px(23) + px(11), width, px(26)),
            11.,
            false,
            ink,
        ) + px(3);
        self.layout.field = Some(Rect(x, y, px(284).min(width), px(34)));
        let hint = t(match p.saved_pin {
            Some(true) => "AttendedKeepPin",
            Some(false) => "AttendedKeepPassword",
            None => "AttendedWithoutCredential",
        });
        self.label(
            hint,
            Rect(x, y + px(34) + px(5), width, px(23)),
            10.,
            false,
            if p.dark {
                self.c.colors.muted
            } else {
                0x626c77
            },
        ) + px(37)
    }

    fn confirmation(&mut self, s: State) -> i32 {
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
        } else if s.expanded || p.automatic {
            "PowerAutomaticReturn"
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
        if restart {
            let check_height = px(26).max(self.c.measure("M", points(12.5, dpi), false, 0).1 + 4);
            self.control(
                ONCE,
                t("PowerSignInOnce"),
                Rect(pad, y, width, check_height),
                12.5,
            );
            let x = pad + px(44);
            let w = width - px(44);
            y = self.label(
                t(if p.available {
                    "PowerSignInHint"
                } else {
                    "OneTimeLoginUnavailable"
                }),
                Rect(x, y + check_height + px(4), w, 0),
                11.5,
                false,
                ink,
            );
            if s.expanded {
                y = self.label(&p.account, Rect(x, y + px(18), w, 0), 12.5, false, ink);
                y = self.label(s.label(p), Rect(x, y + px(6), w, 0), 12.5, false, ink) + px(8);
                self.layout.field = Some(Rect(x, y, w, px(42)));
                y += px(42);
            }
        } else {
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
