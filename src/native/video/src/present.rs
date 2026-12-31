use crate::{
    Frame,
    gdi::{Owned, PARGB, Runtime, check},
    invalid, size,
};
use serde::Deserialize;
use std::{
    io,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::Graphics::{Gdi::HDC, GdiPlus as gp},
    core::w,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CursorPosition {
    pub x: i32,
    pub y: i32,
    pub name: String,
    pub visible: bool,
    pub activity: i64,
    pub click: i64,
}

/// Per-viewer cursor state. Drop or reset at any desktop/session boundary.
#[derive(Default)]
pub struct Cursor {
    geometry: [i32; 4],
    position: Option<CursorPosition>,
    received: Option<Instant>,
    clicked: Option<Instant>,
    changed: bool,
    last_visual: Option<f32>,
    overlay_runtime: Option<std::sync::Arc<Runtime>>,
}

impl Cursor {
    pub fn set_geometry(&mut self, geometry: [i32; 4]) {
        self.changed |= self.geometry != geometry;
        self.geometry = geometry;
    }

    pub fn update(&mut self, position: Option<CursorPosition>) {
        let now = Instant::now();
        if let (Some(next), Some(old)) = (&position, &self.position)
            && next.click != 0
            && next.click != old.click
        {
            self.clicked = Some(now);
        }
        self.received = Some(now);
        self.changed |= self.position != position;
        self.position = position;
    }

    fn visual(&self, now: Instant) -> Option<(&CursorPosition, f32)> {
        let position = self.position.as_ref()?;
        if !position.visible || now.duration_since(self.received?) >= Duration::from_secs(3) {
            return None;
        }
        let pulse = self.clicked.map_or(1.0, |time| {
            (now.duration_since(time).as_secs_f32() / 0.45).min(1.0)
        });
        Some((position, pulse))
    }

    /// Poll on the viewer timer to repaint a pulse or retire a stale label.
    pub fn visual_changed(&mut self) -> bool {
        let pulse = self.visual(Instant::now()).map(|(_, pulse)| pulse);
        let changed = self.last_visual != pulse || (pulse.is_some() && self.changed);
        self.last_visual = pulse;
        self.changed = false;
        changed
    }

    /// Paint the receiver overlay with the very same arrow, label and click
    /// pulse as the viewer. During a drag, retain the local user's pointer too.
    pub fn overlay(
        &mut self,
        area: [i32; 4],
        dpi: u32,
        local: Option<[i32; 2]>,
    ) -> io::Result<Vec<u8>> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DI_NORMAL, DrawIconEx, IDC_ARROW, LoadCursorW,
        };
        let [x, y, w, h] = area;
        if !(1..=16_384).contains(&w) || !(1..=16_384).contains(&h) || w * h > 64 * 1024 * 1024 {
            return Err(invalid("Invalid overlay bounds"));
        }
        if self.overlay_runtime.is_none() {
            self.overlay_runtime = Some(Runtime::acquire()?);
        }
        self.set_geometry(area);
        let mut pixels = vec![0; (w * h * 4) as usize];
        // SAFETY: the premultiplied pixel buffer outlives both GDI+ objects.
        // The system owns the shared arrow handle.
        unsafe {
            let image = Owned::new(
                |out| {
                    gp::GdipCreateBitmapFromScan0(
                        w,
                        h,
                        w * 4,
                        PARGB,
                        pixels.as_mut_ptr(),
                        out.cast(),
                    )
                },
                gp::GdipDisposeImage,
            )?;
            let g = Owned::new(
                |out| gp::GdipGetImageGraphicsContext(image.0, out),
                gp::GdipDeleteGraphics,
            )?;
            paint_cursor(g.0, [0, 0, w, h], self, dpi.clamp(48, 960) as f32 / 96.0)?;
            if let Some([lx, ly]) = local {
                let mut dc = null_mut();
                check(gp::GdipGetDC(g.0, &mut dc))?;
                let drawn = DrawIconEx(
                    dc,
                    lx.saturating_sub(x),
                    ly.saturating_sub(y),
                    LoadCursorW(null_mut(), IDC_ARROW),
                    0,
                    0,
                    0,
                    null_mut(),
                    DI_NORMAL,
                );
                check(gp::GdipReleaseDC(g.0, dc))?;
                if drawn == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(pixels)
    }
}

fn pen(color: u32, width: f32) -> io::Result<Owned<gp::GpPen>> {
    // SAFETY: matching GDI+ constructors and release functions.
    unsafe {
        Owned::new(
            |out| gp::GdipCreatePen1(color, width, gp::UnitWorld, out),
            gp::GdipDeletePen,
        )
    }
}

fn brush(color: u32) -> io::Result<Owned<gp::GpBrush>> {
    // SAFETY: GpSolidFill is a GpBrush.
    unsafe {
        Owned::new(
            |out| gp::GdipCreateSolidFill(color, out.cast()),
            gp::GdipDeleteBrush,
        )
    }
}

fn path() -> io::Result<Owned<gp::GpPath>> {
    // SAFETY: the path is privately owned for this paint.
    unsafe {
        Owned::new(
            |out| gp::GdipCreatePath(gp::FillModeAlternate, out),
            gp::GdipDeletePath,
        )
    }
}

fn margins(g: *mut gp::GpGraphics, [x, y, w, h]: [i32; 4], bg: u32, scale: f32) -> io::Result<()> {
    let base = brush(0xff00_0000 | bg)?;
    let shade = |shift: u32| (((bg >> shift) & 255) * 215 + 127) / 255;
    let lines = pen(
        0xff00_0000 | (shade(16) << 16) | (shade(8) << 8) | shade(0),
        scale,
    )?;
    let stripes = path()?;
    let spacing = (28.0 * scale).round_ties_even().max(1.0) as usize;
    // SAFETY: the graphics context and all brushes and paths are valid for
    // this call. Bounds have been checked once in paint().
    unsafe {
        check(gp::GdipFillRectangleI(g, base.0, x, y, w, h))?;
        for i in (-h..w).step_by(spacing) {
            check(gp::GdipStartPathFigure(stripes.0))?;
            check(gp::GdipAddPathLineI(stripes.0, x + i, y + h, x + i + h, y))?;
        }
        check(gp::GdipDrawPath(g, lines.0, stripes.0))
    }
}

const BLUE: u32 = 0xff25_63eb;

fn label(
    g: *mut gp::GpGraphics,
    name: &str,
    tip: [f32; 2],
    clip: [f32; 4],
    scale: f32,
) -> io::Result<()> {
    let mut name: Vec<_> = name.encode_utf16().take(29).collect();
    if name.len() > 28 {
        name.truncate(27);
        name.push('…' as u16);
    }
    // SAFETY: the font and string data remain live through measurement and
    // drawing. GDI+ receives the explicit UTF-16 length, including no terminator.
    unsafe {
        let family = Owned::new(
            |out| gp::GdipCreateFontFamilyFromName(w!("Segoe UI"), null_mut(), out),
            gp::GdipDeleteFontFamily,
        )?;
        let font = Owned::new(
            |out| gp::GdipCreateFont(family.0, 12.0 * scale, 0, gp::UnitPixel, out),
            gp::GdipDeleteFont,
        )?;
        let mut text = gp::RectF::default();
        check(gp::GdipMeasureString(
            g,
            name.as_ptr(),
            name.len() as i32,
            font.0,
            &gp::RectF::default(),
            null(),
            &mut text,
            null_mut(),
            null_mut(),
        ))?;
        let [left, top, width, height] = clip;
        let (w, h) = (text.Width + 12.0 * scale, text.Height + 5.0 * scale);
        let x = (tip[0] + 18.0 * scale).clamp(left, left.max(left + width - w - 2.0));
        let mut y = tip[1] + 27.0 * scale;
        if y + h > top + height {
            y = tip[1] - h - 3.0 * scale;
        }
        let bubble = path()?;
        let d = 8.0 * scale;
        for (u, v, angle) in [
            (x, y, 180.0),
            (x + w - d, y, 270.0),
            (x + w - d, y + h - d, 0.0),
            (x, y + h - d, 90.0),
        ] {
            check(gp::GdipAddPathArc(bubble.0, u, v, d, d, angle, 90.0))?;
        }
        check(gp::GdipClosePathFigure(bubble.0))?;
        check(gp::GdipFillPath(g, brush(BLUE)?.0, bubble.0))?;
        let origin = gp::RectF {
            X: x + 6.0 * scale,
            Y: y + 2.0 * scale,
            ..Default::default()
        };
        check(gp::GdipDrawString(
            g,
            name.as_ptr(),
            name.len() as i32,
            font.0,
            &origin,
            null(),
            brush(0xffff_ffff)?.0,
        ))
    }
}

fn paint_cursor(
    g: *mut gp::GpGraphics,
    [x, y, w, h]: [i32; 4],
    cursor: &Cursor,
    scale: f32,
) -> io::Result<()> {
    let Some((pos, pulse)) = cursor.visual(Instant::now()) else {
        return Ok(());
    };
    let [gx, gy, gw, gh] = cursor.geometry;
    let (u, v) = (pos.x.saturating_sub(gx), pos.y.saturating_sub(gy));
    if !(0..gw).contains(&u) || !(0..gh).contains(&v) {
        return Ok(());
    }
    let zoom = (w as f32 / gw as f32).min(h as f32 / gh as f32);
    let (cw, ch) = (gw as f32 * zoom, gh as f32 * zoom);
    let left = x as f32 + (w as f32 - cw) / 2.0;
    let top = y as f32 + (h as f32 - ch) / 2.0;
    let (tx, ty) = (left + u as f32 * zoom, top + v as f32 * zoom);
    let clip = [left, top, cw, ch].map(f32::round_ties_even);
    let points = [
        (0, 0),
        (0, 27),
        (7, 21),
        (12, 31),
        (17, 28),
        (12, 18),
        (22, 18),
    ]
    .map(|(px, py)| gp::PointF {
        X: tx + px as f32 * scale,
        Y: ty + py as f32 * scale,
    });
    let arrow = path()?;
    let shadow = pen(0x6400_0000, 4.0 * scale)?;
    let outline = pen(0xffff_ffff, 2.5 * scale)?;
    // SAFETY: all objects live through painting. The entire draw is clipped to
    // the remote monitor rectangle, including the cursor name and click pulse.
    unsafe {
        check(gp::GdipSetClipRect(
            g,
            clip[0],
            clip[1],
            clip[2],
            clip[3],
            gp::CombineModeIntersect,
        ))?;
        check(gp::GdipSetSmoothingMode(g, gp::SmoothingModeAntiAlias))?;
        if pulse < 1.0 {
            let radius = (8.0 + 17.0 * pulse) * scale;
            let alpha = (150.0 * (1.0 - pulse)) as u32;
            let ring = pen((alpha << 24) | (BLUE & 0x00ff_ffff), 2.0 * scale)?;
            check(gp::GdipDrawEllipse(
                g,
                ring.0,
                tx - radius,
                ty - radius,
                2.0 * radius,
                2.0 * radius,
            ))?;
        }
        check(gp::GdipAddPathPolygon(
            arrow.0,
            points.as_ptr(),
            points.len() as i32,
        ))?;
        check(gp::GdipSetPenLineJoin(shadow.0, gp::LineJoinRound))?;
        check(gp::GdipSetPenLineJoin(outline.0, gp::LineJoinRound))?;
        check(gp::GdipDrawPath(g, shadow.0, arrow.0))?;
        check(gp::GdipFillPath(g, brush(BLUE)?.0, arrow.0))?;
        check(gp::GdipDrawPath(g, outline.0, arrow.0))?;
    }
    if !pos.name.is_empty() {
        label(g, &pos.name, [tx, ty], clip, scale)?;
    }
    Ok(())
}

#[test]
fn shared_overlay_has_transparent_background_and_both_pointers() {
    let mut cursor = Cursor::default();
    cursor.update(Some(CursorPosition {
        x: -298,
        y: 8,
        visible: true,
        ..Default::default()
    }));
    let pixels = cursor
        .overlay([-310, 0, 310, 135], 96, Some([-64, 32]))
        .unwrap();
    let opaque = |x: usize, y: usize| pixels[(y * 310 + x) * 4 + 3] != 0;
    assert!(opaque(15, 20));
    assert!(!opaque(100, 100));
    assert!((32..64).any(|y| (246..278).any(|x| opaque(x, y))));
}

/// Paint a frame using the original viewer's zoom, margins, pulse and label.
/// `rect` is [x, y, width, height] in physical pixels. The desktop background
/// is 0xd3d8dc (RRGGBB). None clears just the viewer to black.
///
/// # Safety
/// The caller must pass a live HDC, used exclusively on its owning thread for
/// the duration of this call. No DC or surface reference is retained.
pub unsafe fn paint(
    hdc: HDC,
    rect: [i32; 4],
    frame: Option<&Frame>,
    dpi: u32,
    cursor: Option<&Cursor>,
    background: u32,
) -> io::Result<()> {
    let [x, y, w, h] = rect;
    if w <= 0 || h <= 0 {
        return Ok(());
    }
    if hdc.is_null()
        || w > 65_536
        || h > 65_536
        || x.unsigned_abs() > 1_000_000
        || y.unsigned_abs() > 1_000_000
    {
        return Err(invalid("Invalid viewer destination"));
    }
    let _runtime = Runtime::acquire()?;
    let scale = dpi.clamp(48, 960) as f32 / 96.0;
    // SAFETY: the caller guarantees the HDC. Every GDI+ handle is scoped to
    // this draw, and the immutable BGRA buffer is valid until image disposal.
    unsafe {
        let graphics = Owned::new(
            |out| gp::GdipCreateFromHDC(hdc, out),
            gp::GdipDeleteGraphics,
        )?;
        let g = graphics.0;
        check(gp::GdipSetClipRectI(
            g,
            x,
            y,
            w,
            h,
            gp::CombineModeIntersect,
        ))?;
        let Some(frame) = frame else {
            return check(gp::GdipFillRectangleI(g, brush(0xff00_0000)?.0, x, y, w, h));
        };
        if size(frame.width, frame.height)? != frame.pixels().len() {
            return Err(invalid("Invalid viewer surface"));
        }
        let (iw, ih) = (frame.width as i32, frame.height as i32);
        let zoom = (w as f32 / iw as f32).min(h as f32 / ih as f32);
        let (dw, dh) = ((iw as f32 * zoom) as i32, (ih as f32 * zoom) as i32);
        let (left, top) = (x + (w - dw) / 2, y + (h - dh) / 2);
        if (w, h) != (iw, ih) {
            let mut state = 0;
            check(gp::GdipSaveGraphics(g, &mut state))?;
            if dw > 2 && dh > 2 {
                check(gp::GdipSetClipRectI(
                    g,
                    left + 1,
                    top + 1,
                    dw - 2,
                    dh - 2,
                    gp::CombineModeExclude,
                ))?;
            }
            margins(g, rect, background, scale)?;
            check(gp::GdipRestoreGraphics(g, state))?;
        }
        let image = Owned::new(
            |out| {
                gp::GdipCreateBitmapFromScan0(
                    iw,
                    ih,
                    iw * 4,
                    PARGB,
                    frame.pixels().as_ptr(),
                    out.cast(),
                )
            },
            gp::GdipDisposeImage,
        )?;
        check(gp::GdipDrawImageRectI(g, image.0, left, top, dw, dh))?;
        if let Some(cursor) = cursor {
            paint_cursor(g, rect, cursor, scale)?;
        }
        Ok(())
    }
}
