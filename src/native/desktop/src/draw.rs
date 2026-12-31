//! Windows' native text renderer and GDI+ paths match the original WinForms
//! owner's drawing, including point rounding, ClearType and installed fonts.
use std::{cell::RefCell, collections::HashMap, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::RECT,
        Graphics::{Gdi::*, GdiPlus::*},
    },
    core::w,
};
pub type Color = u32;
pub const WHITE: Color = 0xffffff;
pub const TEAL: Color = 0x0099a5;
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect(pub i32, pub i32, pub i32, pub i32);
impl Rect {
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.0 && y >= self.1 && x < self.0 + self.2 && y < self.1 + self.3
    }
    pub fn inset(self, x: i32, y: i32) -> Self {
        Self(self.0 + x, self.1 + y, self.2 - 2 * x, self.3 - 2 * y)
    }
    pub fn scaled(self, dpi: u32) -> RECT {
        let d = |v: i32| (v as f64 * dpi as f64 / 96.).round_ties_even() as i32;
        RECT {
            left: d(self.0),
            top: d(self.1),
            right: d(self.0 + self.2),
            bottom: d(self.1 + self.3),
        }
    }
}
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub canvas: Color,
    pub surface: Color,
    pub input: Color,
    pub rail: Color,
    pub dim: Color,
    pub selected: Color,
    pub text: Color,
    pub muted: Color,
    pub border: Color,
    pub danger: Color,
}
impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                canvas: 0x1e1e1e,
                surface: 0x252525,
                input: 0x2b2b2b,
                rail: 0x202020,
                dim: 0xadadad,
                selected: 0x353535,
                text: 0xf0f0f0,
                muted: 0xadadad,
                border: 0x444444,
                danger: 0xf48a97,
            }
        } else {
            Self {
                dark,
                canvas: 0xf5fafc,
                surface: WHITE,
                input: 0xfdfdfe,
                rail: 0x172833,
                dim: 0xa8bac2,
                selected: 0x1f4855,
                text: 0x091226,
                muted: 0x6d87ac,
                border: 0xdae6ed,
                danger: 0xde293b,
            }
        }
    }
}
pub struct Drawing(usize);
impl Drawing {
    pub fn start() -> Option<Self> {
        let config = GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: 1,
            ..Default::default()
        };
        let mut token = 0;
        (unsafe { GdiplusStartup(&mut token, &config, null_mut()) } == 0).then_some(Self(token))
    }
}
impl Drop for Drawing {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.0) }
    }
}
pub fn rgb(color: u32) -> u32 {
    ((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff)
}
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
pub struct Canvas {
    pub dc: HDC,
    pub dpi: u32,
    pub colors: Palette,
    monospace: bool,
    fonts: RefCell<HashMap<(i32, bool), HFONT>>,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        for (_, font) in self.fonts.get_mut().drain() {
            unsafe {
                DeleteObject(font);
            }
        }
    }
}
pub const LEFT: u32 = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
pub const RIGHT: u32 = DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
pub const CENTER: u32 = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
pub const WRAP: u32 = DT_LEFT | DT_WORDBREAK;
impl Canvas {
    /// # Safety
    /// The caller must keep the display or memory DC valid on this thread
    /// for the lifetime of the canvas and any shapes drawn through it.
    #[cfg(feature = "embedded")]
    pub unsafe fn from_hdc(dc: HDC, dpi: u32, colors: Palette) -> Self {
        Self::new(dc, dpi, colors)
    }

    pub(crate) fn new(dc: HDC, dpi: u32, colors: Palette) -> Self {
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);
        }
        Self {
            dc,
            dpi,
            colors,
            monospace: false,
            fonts: RefCell::new(HashMap::new()),
        }
    }
    pub fn scale(&self, v: i32) -> i32 {
        (v as f64 * self.dpi as f64 / 96.).round_ties_even() as i32
    }
    pub fn monospace(&self) -> Self {
        let mut canvas = Self::new(self.dc, self.dpi, self.colors);
        canvas.monospace = true;
        canvas
    }
    pub fn fill(&self, b: Rect, color: Color) {
        if b.2 <= 0 || b.3 <= 0 {
            return;
        }
        unsafe {
            let brush = CreateSolidBrush(rgb(color));
            FillRect(self.dc, &b.scaled(self.dpi), brush);
            DeleteObject(brush);
        }
    }
    pub fn clip(&self, b: Rect) -> i32 {
        let r = b.scaled(self.dpi);
        unsafe {
            let saved = SaveDC(self.dc);
            IntersectClipRect(self.dc, r.left, r.top, r.right, r.bottom);
            saved
        }
    }
    pub fn unclip(&self, saved: i32) {
        unsafe {
            RestoreDC(self.dc, saved);
        }
    }
    pub fn font(&self, px: i32, bold: bool) -> HFONT {
        *self
            .fonts
            .borrow_mut()
            .entry((px, bold))
            .or_insert_with(|| unsafe {
                CreateFontW(
                    -self.scale(px),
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
                    if self.monospace {
                        w!("Consolas")
                    } else {
                        w!("Segoe UI")
                    },
                )
            })
    }
    pub fn text(&self, b: Rect, label: &str, px: i32, bold: bool, color: Color, align: u32) {
        if b.2 <= 0 || b.3 <= 0 || label.is_empty() {
            return;
        }
        let mut rect = b.scaled(self.dpi);
        let mut s = wide(label);
        unsafe {
            let old = SelectObject(self.dc, self.font(px, bold));
            SetTextColor(self.dc, rgb(color));
            DrawTextW(
                self.dc,
                s.as_mut_ptr(),
                (s.len() - 1) as i32,
                &mut rect,
                align | DT_NOPREFIX,
            );
            SelectObject(self.dc, old);
        }
    }
    pub fn measure(&self, s: &str, px: i32, bold: bool, width: i32) -> (i32, i32) {
        let mut r = Rect(0, 0, width.max(1), 0).scaled(self.dpi);
        let mut value = wide(s);
        unsafe {
            let old = SelectObject(self.dc, self.font(px, bold));
            DrawTextW(
                self.dc,
                value.as_mut_ptr(),
                (value.len() - 1) as i32,
                &mut r,
                DT_CALCRECT
                    | DT_NOPREFIX
                    | if width > 0 {
                        DT_WORDBREAK
                    } else {
                        DT_SINGLELINE
                    },
            );
            SelectObject(self.dc, old);
        }
        let unscale = |v: i32| (v * 96 + self.dpi as i32 - 1) / self.dpi as i32;
        (unscale(r.right), unscale(r.bottom))
    }
    pub fn round(&self, b: Rect, r: f32, color: Color, border: Option<Color>) {
        if b.2 < 2 || b.3 < 2 {
            return;
        }
        let g = Shape::new(self, b.0, b.1, 1., border.unwrap_or(color), 1.);
        g.round(
            [0.75, 0.75, b.2 as f32 - 1.5, b.3 as f32 - 1.5],
            r,
            Some(color),
            border.is_some(),
        )
    }
    pub fn dot(&self, b: Rect, color: Color) {
        let g = Shape::new(self, b.0, b.1, 1., color, 1.);
        g.disc([0., 0., b.2 as f32, b.3 as f32], color);
    }
    pub fn glyph(&self, b: Rect, key: &str, color: Color) {
        super::icons::paint(self, b, key, color)
    }
}

// Each shape borrows the same device context only for the lifetime of a single
// GDI+ operation. This prevents aliasing between GDI text and GDI+ transforms.
pub struct Shape {
    g: *mut GpGraphics,
    p: *mut GpPen,
}
impl Drop for Shape {
    fn drop(&mut self) {
        unsafe {
            GdipDeletePen(self.p);
            GdipDeleteGraphics(self.g);
        }
    }
}
impl Shape {
    pub fn miter(self) -> Self {
        unsafe {
            GdipSetPenLineJoin(self.p, LineJoinMiter);
        }
        self
    }
    pub fn flat(self) -> Self {
        unsafe {
            GdipSetPenLineCap197819(self.p, LineCapFlat, LineCapFlat, DashCapFlat);
        }
        self
    }
    pub fn new(c: &Canvas, x: i32, y: i32, scale: f32, color: Color, width: f32) -> Self {
        Self::at(
            c,
            c.scale(x) as f32,
            c.scale(y) as f32,
            scale * c.dpi as f32 / 96.,
            color,
            width,
        )
    }
    pub fn icon(c: &Canvas, b: Rect, color: Color, width: f32) -> Self {
        let px = b.scaled(c.dpi);
        let side = (px.right - px.left).min(px.bottom - px.top);
        Self::at(
            c,
            (px.left + px.right - side) as f32 / 2.,
            (px.top + px.bottom - side) as f32 / 2.,
            side as f32 / 24.,
            color,
            width,
        )
    }
    fn at(c: &Canvas, x: f32, y: f32, k: f32, color: Color, width: f32) -> Self {
        let mut g = null_mut();
        let mut p = null_mut();
        unsafe {
            GdipCreateFromHDC(c.dc, &mut g);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipTranslateWorldTransform(g, x, y, MatrixOrderPrepend);
            GdipScaleWorldTransform(g, k, k, MatrixOrderPrepend);
            GdipCreatePen1(0xff000000 | color, width, UnitWorld, &mut p);
            GdipSetPenLineCap197819(p, LineCapRound, LineCapRound, DashCapFlat);
            GdipSetPenLineJoin(p, LineJoinRound);
        }
        Self { g, p }
    }
    pub fn rotate(&self, angle: f32) {
        unsafe {
            GdipTranslateWorldTransform(self.g, 12., 12., MatrixOrderPrepend);
            GdipRotateWorldTransform(self.g, angle, MatrixOrderPrepend);
            GdipTranslateWorldTransform(self.g, -12., -12., MatrixOrderPrepend);
        }
    }
    pub fn line(&self, a: f32, b: f32, c: f32, d: f32) {
        unsafe {
            GdipDrawLine(self.g, self.p, a, b, c, d);
        }
    }
    pub fn band(&self, width: f32, height: f32, color: Color) {
        unsafe {
            let mut brush = null_mut();
            GdipCreateSolidFill(0xff000000 | color, &mut brush);
            GdipFillRectangle(self.g, brush.cast(), 0., 0., width, height);
            GdipDeleteBrush(brush.cast());
        }
    }
    pub fn polyline(&self, xy: &[(f32, f32)]) {
        let points: Vec<_> = xy.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
        unsafe {
            GdipDrawLines(self.g, self.p, points.as_ptr(), points.len() as i32);
        }
    }
    pub fn chain(&self, xy: &[(i32, i32)]) {
        let points: Vec<_> = xy
            .iter()
            .map(|&(x, y)| PointF {
                X: x as f32,
                Y: y as f32,
            })
            .collect();
        unsafe {
            GdipDrawLines(self.g, self.p, points.as_ptr(), points.len() as i32);
        }
    }
    pub fn graph(&self, points: &[(f32, f32)], baseline: f32, color: Color, compact: bool) {
        if points.len() < 2 {
            return;
        }
        let mut path: Vec<_> = points.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
        path.push(PointF {
            X: points.last().unwrap().0,
            Y: baseline,
        });
        path.push(PointF {
            X: points[0].0,
            Y: baseline,
        });
        unsafe {
            let mut brush = null_mut();
            GdipCreateSolidFill((if compact { 18 } else { 25 }) << 24 | color, &mut brush);
            GdipFillPolygon(
                self.g,
                brush.cast(),
                path.as_ptr(),
                path.len() as i32,
                FillModeAlternate,
            );
            GdipDeleteBrush(brush.cast());
            GdipDrawLines(self.g, self.p, path.as_ptr(), points.len() as i32);
        }
    }
    pub fn ellipse(&self, x: f32, y: f32, w: f32, h: f32) {
        unsafe {
            GdipDrawEllipse(self.g, self.p, x, y, w, h);
        }
    }
    pub fn arc(&self, [x, y, w, h]: [f32; 4], start: f32, sweep: f32) {
        unsafe {
            GdipDrawArc(self.g, self.p, x, y, w, h, start, sweep);
        }
    }
    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32) {
        unsafe {
            GdipDrawRectangle(self.g, self.p, x, y, w, h);
        }
    }
    pub fn disc(&self, [x, y, w, h]: [f32; 4], color: Color) {
        unsafe {
            let mut brush = null_mut();
            GdipCreateSolidFill(0xff000000 | color, &mut brush);
            GdipFillEllipse(self.g, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
    }
    pub fn round(&self, [x, y, w, h]: [f32; 4], radius: f32, bg: Option<Color>, outline: bool) {
        let d = (radius * 2.).min(w).min(h);
        unsafe {
            let mut path = null_mut();
            GdipCreatePath(FillModeAlternate, &mut path);
            for (a, b, angle) in [
                (x, y, 180.),
                (x + w - d, y, 270.),
                (x + w - d, y + h - d, 0.),
                (x, y + h - d, 90.),
            ] {
                GdipAddPathArc(path, a, b, d, d, angle, 90.);
            }
            GdipClosePathFigure(path);
            if let Some(color) = bg {
                let mut brush = null_mut();
                GdipCreateSolidFill(0xff000000 | color, &mut brush);
                GdipFillPath(self.g, brush.cast(), path);
                GdipDeleteBrush(brush.cast());
            }
            if outline {
                GdipDrawPath(self.g, self.p, path);
            }
            GdipDeletePath(path);
        }
    }
    pub fn bezier(&self, points: [f32; 8]) {
        let [a, b, c, d, e, f, g, h] = points;
        unsafe {
            GdipDrawBezier(self.g, self.p, a, b, c, d, e, f, g, h);
        }
    }
}
