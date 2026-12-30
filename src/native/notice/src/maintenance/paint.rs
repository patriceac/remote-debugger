use super::*;
use crate::paint::{color, fill};
use windows_sys::Win32::Graphics::GdiPlus as gp;

pub(super) struct Graphics(usize);
impl Graphics {
    pub fn start() -> Option<Self> {
        let mut token = 0;
        let input = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        if unsafe { gp::GdiplusStartup(&mut token, &input, null_mut()) } != 0 {
            return None;
        }
        Some(Self(token))
    }
}
impl Drop for Graphics {
    fn drop(&mut self) {
        unsafe { gp::GdiplusShutdown(self.0) }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Interaction {
    pub hot: bool,
    pub pressed: bool,
    pub focus: bool,
    pub cues: bool,
}
#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub frame: Bounds,
    pub controls: [Bounds; N],
    pub item: i32,
    scale: f32,
    dpi: f32,
    field: Bounds,
}
impl Layout {
    pub(super) fn for_owner(owner: HWND, d: &Display) -> Option<Self> {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut r = RECT::default();
        unsafe {
            if GetMonitorInfoW(
                MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
                &mut info,
            ) == 0
                || GetWindowRect(owner, &mut r) == 0
            {
                return None;
            }
            Self::new(GetDpiForWindow(owner), info.rcWork, r, d)
        }
    }
    pub(super) fn new(dpi: u32, work: RECT, owner: RECT, d: &Display) -> Option<Self> {
        let dpi = dpi as f32 / 96.;
        let s = dpi
            .min((work.right - work.left - 24) as f32 / 674.)
            .min((work.bottom - work.top - 24) as f32 / 724.);
        if s <= 0. {
            return None;
        }
        let mut l = Self {
            frame: Bounds::default(),
            controls: [Bounds::default(); N],
            item: 0,
            scale: s,
            dpi,
            field: Bounds::default(),
        };
        let (w, h) = (l.px(674), l.px(724));
        let x = (owner.left + (owner.right - owner.left - w) / 2).clamp(work.left, work.right - w);
        let y = (owner.top + (owner.bottom - owner.top - h) / 2).clamp(work.top, work.bottom - h);
        l.frame = Bounds(x, y, w, h);
        l.reflow(d).then_some(l)
    }
    fn px(self, n: i32) -> i32 {
        (n as f32 * self.scale).round_ties_even() as i32
    }
    fn b(self, x: i32, y: i32, w: i32, h: i32) -> Bounds {
        Bounds(self.px(x), self.px(y), self.px(w), self.px(h))
    }
    fn body(self, x: i32, y: i32, w: i32, h: i32) -> Bounds {
        let mut b = self.b(x, y, w, h);
        b.0 += self.px(35);
        b.1 += self.px(198);
        b
    }
    pub(super) fn reflow(&mut self, d: &Display) -> bool {
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            return false;
        }
        let s = self.scale;
        let (first, _) = measure(dc, &d.first, 21. * s, true);
        let (second, _) = measure(dc, &d.second, 21. * s, true);
        let (primary, _) = measure(dc, &d.action, 20. * s, false);
        let (_, editor_text) = measure(dc, "0", 21. * s, false);
        unsafe {
            DeleteDC(dc);
        }
        if first == 0 || second == 0 || primary == 0 || editor_text == 0 {
            return false;
        }
        let split = 174.max(73 + (first as f32 / s) as i32);
        let tab = 222.max(42 + (second as f32 / s) as i32);
        let width = self.px(168).max(primary + self.px(22));
        let right = self.px(646) - width;
        let left = right - self.px(12) - self.px(126);
        self.field = self.body(0, 159, 602, 49);
        // Font.Height + 2. Forms uses the em-to-line ratio of Segoe UI.
        self.item = (21. * s * 2724. / 2048.).ceil() as i32 + 2;
        let Bounds(x, y, w, h) = self.field;
        // Layout uses the control's preferred height (GDI text height + 8)
        // before the owner-drawn combo clamps its actual height to ItemHeight + 6.
        let preferred = editor_text + 8;
        let common = [
            self.b(108, 27, 482, 44),
            self.b(108, 69, 506, 33),
            self.b(612, 20, 42, 42),
            self.b(35, 122, split - 35, 50),
            self.b(split + 6, 122, tab, 50),
            self.body(0, 10, 602, 34),
            self.body(if d.debugger { 5 } else { 60 }, 53, 540, 36),
            self.body(0, 119, 600, 33),
            Bounds(x + 12, y + (h - preferred) / 2, w - 24, self.item + 6),
            self.body(0, 234, 300, 34),
            self.body(300, 234, 302, 34),
            self.b(96, 499, 542, 91),
            Bounds(self.px(65), self.px(634), left - self.px(74), self.px(65)),
            Bounds(left, self.px(641), self.px(126), self.px(54)),
            Bounds(right, self.px(641), width, self.px(54)),
        ];
        self.controls[..BASIC].copy_from_slice(&common);
        if d.add.is_some() {
            self.field = self.body(0, 17, 604, 55);
            let Bounds(x, y, _, h) = self.field;
            let edit_height = self.item - 2;
            self.controls[QUERY] = Bounds(
                x + self.px(58),
                y + (h - edit_height) / 2,
                self.px(532),
                edit_height,
            );
            self.controls[SEARCH] =
                Bounds(x + self.px(4), y + self.px(4), self.px(47), self.px(47));
            self.controls[RESULTS] = self.body(0, 101, 604, 169);
            self.controls[PACKAGE] = self.review(0, 10, 603, 52);
            for index in 0..4 {
                let top = 81 + index as i32 * 45;
                self.controls[PAIRS + index * 2] = self.review(0, top, 208, 38);
                self.controls[PAIRS + index * 2 + 1] = self.review(212, top, 390, 38);
            }
            self.controls[VERIFIED] = self.review(60, 278, 535, 38);
        }
        d.indices().all(|i| {
            matches!(i, QUERY_LABEL | RESULTS_LABEL)
                || self.controls[i].2 > 0 && self.controls[i].3 > 0
        })
    }
    fn review(self, x: i32, y: i32, w: i32, h: i32) -> Bounds {
        let mut b = self.b(x, y, w, h);
        b.0 += self.px(35);
        b.1 += self.px(122);
        b
    }
    pub fn row_height(self) -> i32 {
        self.px(82)
    }
    pub fn search_px(self) -> i32 {
        // TextBox uses Font.ToHfont, unlike TextRenderer's ceiling.
        self.px(21)
    }
}

fn font(dc: HDC, px: f32, bold: bool, icon: bool, draw: impl FnOnce() -> i32) -> i32 {
    unsafe {
        let f = CreateFontW(
            -(px.ceil() as i32),
            0,
            0,
            0,
            if bold { 700 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            DEFAULT_QUALITY as u32,
            0,
            if icon {
                w!("Segoe MDL2 Assets")
            } else {
                w!("Segoe UI")
            },
        );
        if f.is_null() {
            return 0;
        }
        let saved = SaveDC(dc);
        let result = if saved != 0 && !SelectObject(dc, f).is_null() {
            draw()
        } else {
            0
        };
        if saved != 0 {
            RestoreDC(dc, saved);
        }
        DeleteObject(f);
        result
    }
}
fn measure(dc: HDC, s: &str, px: f32, bold: bool) -> (i32, i32) {
    let mut value = wide(s);
    let mut height = 0;
    let width = font(dc, px, bold, false, || unsafe {
        let mut metric = TEXTMETRICW::default();
        let mut r = RECT::default();
        if GetTextMetricsW(dc, &mut metric) == 0
            || DrawTextW(
                dc,
                value.as_mut_ptr(),
                -1,
                &mut r,
                DT_CALCRECT | DT_SINGLELINE,
            ) == 0
        {
            return 0;
        }
        height = metric.tmHeight;
        let overhang = metric.tmHeight as f32 / 6.;
        r.right + overhang.ceil() as i32 + (overhang * 1.5).ceil() as i32
    });
    (width, height)
}
struct Text<'a> {
    s: &'a str,
    px: f32,
    bold: bool,
    ink: u32,
    flags: u32,
}
impl Text<'_> {
    fn draw(&self, dc: HDC, mut r: RECT) -> bool {
        if self.s.is_empty() {
            return true;
        }
        let mut value = wide(self.s);
        font(
            dc,
            self.px,
            self.bold,
            matches!(self.s, "\u{e90f}" | "\u{e721}" | "\u{e73e}"),
            || unsafe {
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, color(self.ink));
                let flags = self.flags | DT_NOPREFIX | DT_END_ELLIPSIS;
                let wrap = flags & (DT_WORDBREAK | DT_CENTER | DT_VCENTER) != 0;
                if wrap {
                    let mut m = r;
                    DrawTextW(dc, value.as_mut_ptr(), -1, &mut m, flags | DT_CALCRECT);
                    if m.bottom < r.bottom {
                        r.top += (r.bottom - r.top) / 2 - (m.bottom - m.top) / 2
                    }
                }
                DrawTextW(
                    dc,
                    value.as_mut_ptr(),
                    -1,
                    &mut r,
                    flags | if wrap { 0 } else { DT_SINGLELINE | DT_VCENTER },
                )
            },
        ) != 0
    }
}
impl Display {
    pub(super) fn bg(&self) -> u32 {
        if self.dark { 0x252525 } else { 0xffffff }
    }
    pub(super) fn ink(&self) -> u32 {
        if self.dark { 0xf0f0f0 } else { 0x0d1436 }
    }
    fn muted(&self) -> u32 {
        if self.dark { 0xadadad } else { 0x4a5c88 }
    }
    fn danger(&self) -> u32 {
        if self.dark { 0xf48a97 } else { 0xb22222 }
    }
    pub(super) fn field(&self) -> u32 {
        if self.dark {
            0x2b2b2b
        } else if self.can_choose || self.add.is_some() && !self.busy {
            0xfdfdfe
        } else {
            0xedf3f7
        }
    }
}

struct Shape {
    g: *mut gp::GpGraphics,
    p: *mut gp::GpPen,
}
impl Drop for Shape {
    fn drop(&mut self) {
        unsafe {
            gp::GdipDeletePen(self.p);
            gp::GdipDeleteGraphics(self.g);
        }
    }
}
impl Shape {
    fn new(dc: HDC, ink: u32, width: f32) -> Option<Self> {
        unsafe {
            let mut g = null_mut();
            let mut p = null_mut();
            if gp::GdipCreateFromHDC(dc, &mut g) != 0 {
                return None;
            }
            if gp::GdipCreatePen1(0xff000000 | ink, width, gp::UnitWorld, &mut p) != 0 {
                gp::GdipDeleteGraphics(g);
                return None;
            }
            gp::GdipSetSmoothingMode(g, gp::SmoothingModeAntiAlias);
            Some(Self { g, p })
        }
    }
    fn round(
        &self,
        rect: gp::RectF,
        diameter: f32,
        fill: Option<u32>,
        gradient: bool,
        border: bool,
    ) -> bool {
        unsafe {
            let mut path = null_mut();
            if gp::GdipCreatePath(gp::FillModeAlternate, &mut path) != 0 {
                return false;
            }
            let x = rect.X;
            let y = rect.Y;
            let size = diameter.min(rect.Width).min(rect.Height);
            let right = x + rect.Width - size;
            let bottom = y + rect.Height - size;
            let mut ok = true;
            for (a, b, angle) in [
                (x, y, 180.),
                (right, y, 270.),
                (right, bottom, 0.),
                (x, bottom, 90.),
            ] {
                ok &= gp::GdipAddPathArc(path, a, b, size, size, angle, 90.) == 0;
            }
            ok &= gp::GdipClosePathFigure(path) == 0;
            if let Some(rgb) = fill {
                let mut brush: *mut gp::GpBrush = null_mut();
                let color = 0xff000000 | rgb;
                ok &= if gradient {
                    gp::GdipCreateLineBrushFromRect(
                        &rect,
                        color,
                        0xff006a82,
                        gp::LinearGradientModeVertical,
                        gp::WrapModeTile,
                        (&mut brush as *mut *mut gp::GpBrush).cast(),
                    ) == 0
                } else {
                    gp::GdipCreateSolidFill(color, (&mut brush as *mut *mut gp::GpBrush).cast())
                        == 0
                };
                if !brush.is_null() {
                    ok &= gp::GdipFillPath(self.g, brush, path) == 0;
                    gp::GdipDeleteBrush(brush);
                }
            }
            if border {
                ok &= gp::GdipDrawPath(self.g, self.p, path) == 0
            }
            gp::GdipDeletePath(path);
            ok
        }
    }
}
fn glyph(dc: HDC, b: Bounds, id: usize, ink: u32) -> bool {
    let Some(shape) = Shape::new(
        dc,
        ink,
        match id {
            IDENTITY => 1.3,
            PACKAGE => 1.15,
            _ => 1.5,
        },
    ) else {
        return false;
    };
    let (g, p) = (shape.g, shape.p);
    let size = b.2.min(b.3) as f32;
    unsafe {
        gp::GdipTranslateWorldTransform(
            g,
            b.0 as f32 + (b.2 as f32 - size) / 2.,
            b.1 as f32 + (b.3 as f32 - size) / 2.,
            gp::MatrixOrderPrepend,
        );
        gp::GdipScaleWorldTransform(g, size / 24., size / 24., gp::MatrixOrderPrepend);
        gp::GdipSetPenLineCap197819(p, gp::LineCapRound, gp::LineCapRound, gp::DashCapFlat);
        gp::GdipSetPenLineJoin(p, gp::LineJoinRound);
        let line = |x, y, w, h| gp::GdipDrawLine(g, p, x, y, w, h) == 0;
        match id {
            PACKAGE => {
                let points = [(2, 7), (12, 2), (22, 7), (22, 17), (12, 22), (2, 17)]
                    .map(|(x, y)| gp::Point { X: x, Y: y });
                let top = [(2, 7), (12, 12), (22, 7)].map(|(x, y)| gp::Point { X: x, Y: y });
                gp::GdipDrawPolygonI(g, p, points.as_ptr(), 6) == 0
                    && gp::GdipDrawLinesI(g, p, top.as_ptr(), 3) == 0
                    && line(12., 12., 12., 22.)
                    && line(7., 9.5, 17., 4.5)
            }
            IDENTITY => {
                gp::GdipDrawEllipse(g, p, 7.5, 3., 9., 9.) == 0
                    && gp::GdipDrawArc(g, p, 4., 14., 16., 12., 180., 180.) == 0
                    && line(4., 20., 20., 20.)
            }
            DISMISS => line(4., 4., 20., 20.) && line(20., 4., 4., 20.),
            HINT => {
                gp::GdipDrawEllipse(g, p, 2., 2., 20., 20.) == 0
                    && line(12., 10., 12., 17.)
                    && line(12., 6., 12., 6.5)
            }
            _ => {
                let points = [
                    gp::PointF { X: 5., Y: 9. },
                    gp::PointF { X: 12., Y: 16. },
                    gp::PointF { X: 19., Y: 9. },
                ];
                gp::GdipDrawLines(g, p, points.as_ptr(), 3) == 0
            }
        }
    }
}

pub(super) fn base(dc: HDC, d: &Display, l: Layout, focus: bool) -> bool {
    if !fill(dc, Bounds(0, 0, l.frame.2, l.frame.3).rect(), d.bg(), false) {
        return false;
    }
    {
        let Some(lines) = Shape::new(
            dc,
            if d.dark { 0x444444 } else { 0xcdd7e5 },
            l.scale.max(1.),
        ) else {
            return false;
        };
        unsafe {
            gp::GdipSetSmoothingMode(lines.g, gp::SmoothingModeNone);
            for y in [181, 495, 608] {
                if y == 181 && d.reviewing() {
                    continue;
                }
                if gp::GdipDrawLineI(lines.g, lines.p, l.px(35), l.px(y), l.px(639), l.px(y)) != 0 {
                    return false;
                }
            }
            if !d.status.is_empty() {
                gp::GdipSetSmoothingMode(lines.g, gp::SmoothingModeAntiAlias);
                let mut brush = null_mut();
                let dot = if d.failed {
                    d.danger()
                } else if d.done {
                    0x0099a5
                } else if d.dark {
                    0xadadad
                } else {
                    0x96a4b8
                };
                if gp::GdipCreateSolidFill(0xff000000 | dot, &mut brush) != 0 {
                    return false;
                }
                let ok = gp::GdipFillEllipseI(
                    lines.g,
                    brush.cast(),
                    l.px(34) + 1,
                    l.px(658) + 1,
                    l.px(18) - 2,
                    l.px(18) - 2,
                ) == 0;
                gp::GdipDeleteBrush(brush.cast());
                if !ok {
                    return false;
                }
            }
        }
    }
    let tab = l.controls[if d.debugger { SECOND } else { FIRST }];
    let icon = l.b(28, 31, 58, 58);
    if !d.reviewing()
        && !fill(
            dc,
            Bounds(tab.0, l.px(176), tab.2, l.px(6)).rect(),
            0x0099a5,
            false,
        )
        || !(if d.add.is_some() {
            glyph(dc, icon, PACKAGE, d.ink())
        } else {
            symbol(dc, icon, "\u{e90f}", d.ink())
        })
        || !glyph(dc, l.b(36, 525, 36, 36), HINT, d.muted())
        || d.add.is_none() && !d.debugger && !glyph(dc, l.body(0, 48, 41, 46), IDENTITY, d.ink())
    {
        return false;
    }
    if d.reviewing() {
        return symbol(
            dc,
            l.review(0, 275, 42, 42),
            "\u{e73e}",
            if d.dark { d.muted() } else { 0x008775 },
        );
    }
    let b = l.field;
    if !fill(dc, b.rect(), d.field(), false) {
        return false;
    }
    let Some(outline) = Shape::new(
        dc,
        if focus {
            0x0099a5
        } else if d.dark {
            0x444444
        } else {
            0xc8d5e5
        },
        1.,
    ) else {
        return false;
    };
    outline.round(
        gp::RectF {
            X: b.0 as f32,
            Y: b.1 as f32,
            Width: (b.2 - 1) as f32,
            Height: (b.3 - 1) as f32,
        },
        8.,
        None,
        false,
        true,
    )
}

pub(super) fn control(
    dc: HDC,
    d: &Display,
    l: Layout,
    i: usize,
    mut r: RECT,
    state: Interaction,
) -> bool {
    if matches!(i, QUERY_LABEL | RESULTS_LABEL) {
        return true;
    }
    if !fill(dc, r, if i == SEARCH { d.field() } else { d.bg() }, false) {
        return false;
    }
    let active = i == if d.debugger { SECOND } else { FIRST };
    let mut ink = match i {
        STATUS if d.failed => d.danger(),
        TARGET | STATUS => d.muted(),
        FIRST | SECOND if !active => d.muted(),
        PRIMARY => 0xffffff,
        _ => d.ink(),
    };
    if button(i) {
        let enabled = d.enabled(i);
        if !enabled {
            ink = if d.dark { d.muted() } else { 0x70869a }
        }
        let focused = state.focus && !matches!(i, FIRST | SECOND);
        let edge = if state.focus {
            0x087f83
        } else if d.dark {
            0x444444
        } else {
            0xbac5d9
        };
        if d.high_contrast {
            let mut frame = r;
            unsafe {
                DrawFrameControl(
                    dc,
                    &mut frame,
                    DFC_BUTTON,
                    DFCS_BUTTONPUSH
                        | if !enabled {
                            DFCS_INACTIVE
                        } else if state.pressed {
                            DFCS_PUSHED
                        } else {
                            0
                        },
                );
                ink = color(GetSysColor(if enabled {
                    COLOR_BTNTEXT
                } else {
                    COLOR_GRAYTEXT
                }));
            }
        } else {
            let fill = match (enabled, i == PRIMARY, d.dark, state.pressed, state.hot) {
                (false, _, true, ..) => 0x2b2b2b,
                (false, ..) => 0xeef2f5,
                (_, true, _, true, _) => 0x005b68,
                (_, true, _, _, true) => 0x00a0b7,
                (_, true, ..) => 0x0097ab,
                (_, _, true, true, _) => 0x171717,
                (_, _, true, _, true) => 0x2d2d2d,
                (_, _, false, true, _) => 0x9d9d9d,
                _ => d.bg(),
            };
            let Some(frame) = Shape::new(dc, edge, l.dpi) else {
                return false;
            };
            let rect = gp::RectF {
                X: r.left as f32 + 0.75,
                Y: r.top as f32 + 0.75,
                Width: (r.right - r.left) as f32 - 1.5,
                Height: (r.bottom - r.top) as f32 - 1.5,
            };
            if !frame.round(
                rect,
                12. * l.dpi,
                Some(fill),
                i == PRIMARY && enabled,
                i == CLOSE || focused,
            ) {
                return false;
            }
        }
        if state.focus && state.cues {
            let rect = RECT {
                left: r.left + 5,
                top: r.top + 5,
                right: r.right - 5,
                bottom: r.bottom - 5,
            };
            unsafe {
                DrawFocusRect(dc, &rect);
            }
        }
        if i == SEARCH {
            return symbol(
                dc,
                Bounds(
                    r.left + 8,
                    r.top + 8,
                    r.right - r.left - 16,
                    r.bottom - r.top - 16,
                ),
                "\u{e721}",
                ink,
            );
        }
        if i == DISMISS {
            return glyph(
                dc,
                Bounds(
                    r.left + 8,
                    r.top + 8,
                    r.right - r.left - 16,
                    r.bottom - r.top - 16,
                ),
                i,
                ink,
            );
        }
        r.left += 4;
        r.right -= 4;
    }
    let px = match i {
        TITLE => 30.,
        PACKAGE => 29.,
        HINT | PRIMARY | CLOSE => 20.,
        STATUS => 19.5,
        _ => 21.,
    };
    let flags = match i {
        HINT | STATUS => DT_WORDBREAK,
        VERSION => DT_RIGHT,
        _ if button(i) => DT_CENTER,
        _ => 0,
    };
    Text {
        s: d.caption(i),
        px: px * l.scale,
        bold: matches!(i, TITLE | PACKAGE) || active,
        ink,
        flags,
    }
    .draw(dc, r)
}
pub(super) fn combo(dc: HDC, d: &Display, l: Layout, r: RECT) -> bool {
    let ink = d.ink();
    fill(dc, r, d.field(), false)
        && Text {
            s: d.caption(CHOICE),
            px: 21. * l.scale,
            bold: false,
            ink,
            flags: DT_VCENTER,
        }
        .draw(
            dc,
            RECT {
                right: r.right - 30,
                ..r
            },
        )
        && glyph(
            dc,
            Bounds(r.right - 22, r.top + (r.bottom - r.top - 20) / 2, 20, 20),
            CHOICE,
            ink,
        )
}
pub(super) fn popup(dc: HDC, item: &str, l: Layout, r: RECT, selected: bool, focus: bool) -> bool {
    unsafe {
        let bg = if selected {
            COLOR_HIGHLIGHT
        } else {
            COLOR_WINDOW
        };
        let ink = color(GetSysColor(if selected {
            COLOR_HIGHLIGHTTEXT
        } else {
            COLOR_WINDOWTEXT
        }));
        FillRect(dc, &r, GetSysColorBrush(bg)) != 0
            && Text {
                s: item,
                px: 21. * l.scale,
                bold: false,
                ink,
                flags: 0,
            }
            .draw(dc, r)
            && (!focus || DrawFocusRect(dc, &r) != 0)
    }
}

fn symbol(dc: HDC, b: Bounds, glyph: &str, ink: u32) -> bool {
    Text {
        s: glyph,
        ink,
        px: (b.2.min(b.3) as f32 * 0.72).max(9.),
        bold: false,
        flags: DT_CENTER,
    }
    .draw(dc, b.rect())
}
pub(super) fn result(
    dc: HDC,
    d: &Display,
    l: Layout,
    r: RECT,
    row: &ResultRow,
    selected: bool,
) -> bool {
    if !fill(dc, r, d.bg(), false) {
        return false;
    }
    if selected {
        let Some(shape) = Shape::new(dc, 0, 1.) else {
            return false;
        };
        unsafe {
            gp::GdipSetSmoothingMode(shape.g, gp::SmoothingModeNone);
        }
        if !shape.round(
            gp::RectF {
                X: r.left as f32,
                Y: r.top as f32,
                Width: (r.right - r.left) as f32,
                Height: (r.bottom - r.top) as f32,
            },
            (l.px(6) * 2) as f32,
            Some(if d.dark { 0x15474f } else { 0xd7f4f6 }),
            false,
            false,
        ) {
            return false;
        }
    }
    let x = r.left + l.px(20);
    let y = r.top + l.px(7);
    let w = r.right - r.left - l.px(40);
    Text {
        s: &row.name,
        px: 22. * l.scale,
        bold: true,
        ink: d.ink(),
        flags: 0,
    }
    .draw(dc, Bounds(x, y, w - l.px(152), l.px(34)).rect())
        && Text {
            s: &row.version,
            px: 19.5 * l.scale,
            bold: false,
            ink: d.ink(),
            flags: DT_RIGHT,
        }
        .draw(dc, Bounds(x + w - l.px(148), y, l.px(148), l.px(34)).rect())
        && Text {
            s: &row.id,
            px: 19.5 * l.scale,
            bold: false,
            ink: d.muted(),
            flags: 0,
        }
        .draw(dc, Bounds(x, y + l.px(33), w, l.px(32)).rect())
}
