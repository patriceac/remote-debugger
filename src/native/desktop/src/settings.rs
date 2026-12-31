//! SettingsDialog.cs, ViewerComboBox and WorkspaceButton. Draw into the
//! workspace after video presentation so the owner keeps its 15% shade.
//! Only a confirmed combo selection persists. Close and Esc dismiss the
//! dialog without reverting choices that were already saved.
use crate::{
    App,
    draw::{CENTER, Canvas, LEFT, Rect, Shape, TEAL, WHITE, WRAP, rgb},
    model::{Action, View},
    preferences::{Language, Preferences, Theme},
};
use std::{io, path::Path, ptr::null_mut, time::Instant};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{
        Gdi::*,
        GdiPlus::{GdipCreateFromHDC, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipFillRectangleI},
    },
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use Action::{CloseSettings, Language as Locale, SetChoice, Theme as Appearance};

const TABS: [Action; 3] = [Appearance, Locale, CloseSettings];
const THEMES: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];
const LANGUAGES: [Language; 4] = [Language::System, Language::English, Language::French, Language::Spanish];

#[derive(Default)]
pub struct Settings {
    caption: Rect,
    drag: Option<(i32, i32)>,
    pressed: Option<Rect>,
    close_hot: bool,
    close_box: Rect,
    dismiss_key: Option<u16>,
    keys: bool,
    prefix: String,
    last_key: Option<Instant>,
    wheel: i32,
}

fn options(field: Action) -> usize {
    match field {
        Appearance => THEMES.len(),
        Locale => LANGUAGES.len(),
        _ => 0,
    }
}
fn current(prefs: Preferences, field: Action) -> usize {
    match field {
        Appearance => prefs.theme as usize,
        Locale => prefs.language as usize,
        _ => 0,
    }
}
pub(super) fn option_name(lang: Language, field: Action, i: usize) -> &'static str {
    match (field, i) {
        (Appearance, 1) => lang.text("ThemeLight"),
        (Appearance, 2) => lang.text("ThemeDark"),
        (Locale, 1) => "English",
        (Locale, 2) => "Français",
        (Locale, 3) => "Español",
        _ => lang.text("SystemDefault"),
    }
}

// Keep the original per-user files and selection semantics. The isolated UI
// preview uses the same updates with no save root.
fn choose(prefs: &mut Preferences, field: Action, index: usize, root: Option<&Path>) -> io::Result<()> {
    match field {
        Appearance if index < THEMES.len() => {
            prefs.theme = THEMES[index];
            if let Some(root) = root {
                prefs.save_theme(root)?
            }
        }
        Locale if index < LANGUAGES.len() => {
            prefs.language = LANGUAGES[index];
            if let Some(root) = root {
                prefs.save_language(root)?
            }
        }
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    }
    Ok(())
}
fn next_tab(current: Action, back: bool) -> Action {
    let index = TABS.iter().position(|&a| a == current).unwrap_or(2);
    TABS[(index + if back { 2 } else { 1 }) % 3]
}
fn next_option(field: Action, i: usize, key: u16) -> Option<usize> {
    let last = options(field).checked_sub(1)?;
    Some(match key {
        VK_HOME | VK_PRIOR => 0,
        VK_END | VK_NEXT => last,
        VK_UP | VK_LEFT => i.saturating_sub(1),
        VK_DOWN | VK_RIGHT => i.saturating_add(1).min(last),
        _ => return None,
    })
}
impl View {
    fn settings_field(&self) -> Option<Action> {
        self.dropdown.or(self.focus).filter(|a| matches!(a, Appearance | Locale))
    }
    fn highlighted(&self, field: Action) -> usize {
        if let Some(SetChoice(i)) = self.focus
            && self.dropdown == Some(field)
            && i < options(field)
        {
            i
        } else {
            current(self.prefs, field)
        }
    }
    fn dismiss_list(&mut self) {
        if let Some(field) = self.dropdown.take() {
            self.focus = Some(field)
        }
        self.settings_ui.prefix.clear();
    }
    fn discard_pointer(&mut self) {
        self.settings_ui.drag = None;
        self.settings_ui.pressed = None;
        self.settings_ui.dismiss_key = None;
        self.pressed = None;
        self.pointer = None;
    }
    fn settings_command(&mut self, a: Action, save: bool) {
        match a {
            Action::Settings if !self.modal => {
                self.settings_ui = Settings::default();
                self.modal = true;
                self.modal_offset = (0, 0);
                self.dropdown = None;
                self.focus = Some(CloseSettings);
                self.discard_pointer();
                self.areas.clear();
            }
            CloseSettings if self.modal => {
                self.modal = false;
                self.dropdown = None;
                self.modal_offset = (0, 0);
                self.focus = None;
                self.discard_pointer();
                self.settings_ui = Settings::default();
                self.areas.clear();
            }
            Appearance | Locale if self.modal => {
                self.settings_ui.prefix.clear();
                if self.dropdown == Some(a) {
                    self.dismiss_list()
                } else {
                    self.dropdown = Some(a);
                    self.focus = Some(SetChoice(current(self.prefs, a)));
                }
            }
            SetChoice(i) if self.modal => {
                let Some(field) = self.settings_field() else { return };
                if i >= options(field) {
                    return;
                }
                if self.dropdown.is_some() {
                    self.dismiss_list();
                }
                self.focus = Some(field);
                if current(self.prefs, field) != i {
                    let result = choose(&mut self.prefs, field, i, save.then_some(self.root.as_path()));
                    if field == Locale {
                        self.language = self.prefs.language.resolved();
                    }
                    self.status.preference_notice = result.err().map(|_| {
                        if field == Appearance { "ThemeSaveFailed" } else { "LanguageSaveFailed" }
                    });
                }
            }
            _ => {}
        }
    }
    fn settings_key(&mut self, key: u16, shift: bool, alt: bool, save: bool) {
        self.settings_ui.keys = true;
        // Printable WM_KEYDOWN precedes WM_CHAR. Preserve the search prefix
        // until navigation, a focus change or the type-ahead timeout.
        if matches!(key, VK_TAB | VK_ESCAPE | VK_RETURN | VK_SPACE | VK_F4 | VK_PRIOR..=VK_DOWN) {
            self.settings_ui.prefix.clear();
        }
        let field = self.settings_field();
        let selected = field.map(|a| self.highlighted(a));
        match key {
            VK_ESCAPE if self.dropdown.is_some() => self.dismiss_list(),
            VK_ESCAPE => self.settings_command(CloseSettings, save),
            VK_F4 if alt => self.settings_command(CloseSettings, save),
            VK_TAB => {
                if self.dropdown.is_some()
                    && let Some(i) = selected
                {
                    self.settings_command(SetChoice(i), save);
                }
                self.focus = Some(next_tab(field.unwrap_or(CloseSettings), shift));
            }
            VK_RETURN | VK_SPACE if self.dropdown.is_some() => {
                if let Some(i) = selected {
                    self.settings_command(SetChoice(i), save);
                }
            }
            VK_RETURN => self.settings_command(CloseSettings, save),
            VK_SPACE if field.is_none() => self.settings_command(CloseSettings, save),
            VK_SPACE | VK_F4 | VK_UP | VK_DOWN if alt || matches!(key, VK_F4 | VK_SPACE) => {
                if let Some(a) = field {
                    if self.dropdown.is_some() {
                        self.settings_command(SetChoice(self.highlighted(a)), save);
                    } else {
                        self.settings_command(a, save)
                    }
                }
            }
            _ => {
                if let Some(a) = field
                    && let Some(i) = next_option(a, self.highlighted(a), key)
                {
                    if self.dropdown.is_some() {
                        self.focus = Some(SetChoice(i))
                    } else {
                        self.settings_command(SetChoice(i), save)
                    }
                }
            }
        }
    }
    fn settings_char(&mut self, unit: u16, save: bool) {
        let Some(ch) = char::from_u32(unit as u32).filter(|c| !c.is_control() && !c.is_whitespace()) else { return };
        let Some(a) = self.settings_field() else { return };
        let now = Instant::now();
        let state = &mut self.settings_ui;
        if state.last_key.is_none_or(|t| now.saturating_duration_since(t).as_millis() > 1000) {
            state.prefix.clear();
        }
        state.last_key = Some(now);
        if state.prefix.len() > 64 {
            state.prefix.clear()
        }
        state.prefix.extend(ch.to_lowercase());
        let search =
            |s: &str| (0..options(a)).find(|&i| option_name(self.language, a, i).to_lowercase().starts_with(s));
        let found = search(&state.prefix).or_else(|| {
            state.prefix = ch.to_lowercase().collect();
            search(&state.prefix)
        });
        if let Some(i) = found {
            if self.dropdown.is_some() {
                self.focus = Some(SetChoice(i))
            } else {
                self.settings_command(SetChoice(i), save)
            }
        }
    }
}
impl App {
    fn settings_applied(&mut self, before: Preferences) {
        if before.theme != self.view.prefs.theme {
            self.dark = self.view.prefs.theme.dark();
            crate::window::titlebar(self.hwnd, self.dark);
        }
        self.dirty = true;
    }
    pub fn settings_action(&mut self, a: Action) {
        let before = self.view.prefs;
        self.view.settings_command(a, !self.isolated);
        self.settings_applied(before);
    }
    pub fn settings_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM, x: i32, y: i32) -> bool {
        if !self.view.modal {
            return false;
        }
        let before = self.view.prefs;
        let save = !self.isolated;
        let v = &mut self.view;
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let key = wp as u16;
                if lp & (1 << 30) != 0 && matches!(key, VK_SPACE | VK_RETURN | VK_F4 | VK_ESCAPE) {
                    return true;
                }
                let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
                let alt = msg == WM_SYSKEYDOWN && lp & (1 << 29) != 0;
                // TranslateMessage queues WM_CHAR before dispatch. Keep the
                // modal active through key-up so a dismissing Enter or Space
                // never reaches an editor or the underlying shared desktop.
                if key == VK_F4 && alt
                    || v.dropdown.is_none()
                        && (matches!(key, VK_ESCAPE | VK_RETURN) || key == VK_SPACE && v.settings_field().is_none())
                {
                    v.settings_ui.dismiss_key = Some(key);
                } else {
                    v.settings_key(key, shift, alt, save);
                }
            }
            WM_KEYUP | WM_SYSKEYUP if v.settings_ui.dismiss_key == Some(wp as u16) => {
                v.settings_command(CloseSettings, save)
            }
            WM_CHAR => v.settings_char(wp as u16, save),
            WM_SYSCHAR | WM_KEYUP | WM_SYSKEYUP | WM_MOUSEHWHEEL => return true,
            WM_MOUSEWHEEL => {
                let s = &mut v.settings_ui;
                s.wheel = s.wheel.saturating_add((wp >> 16) as i16 as i32);
                let ticks = (s.wheel / 120).clamp(-4, 4);
                s.wheel %= 120;
                if let Some(a @ (Appearance | Locale)) = v.hit(x, y)
                    && v.dropdown.is_none()
                {
                    v.focus = Some(a)
                }
                for _ in 0..ticks.unsigned_abs() {
                    v.settings_key(if ticks > 0 { VK_UP } else { VK_DOWN }, false, false, save);
                }
                v.settings_ui.keys = false;
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                v.settings_ui.keys = false;
                let target = v.areas.iter().rev().find(|(b, _)| b.contains(x, y)).copied();
                if !matches!(target, Some((_, SetChoice(_)))) && target.map(|(_, a)| a) != v.dropdown {
                    v.dismiss_list()
                }
                if v.settings_ui.caption.contains(x, y) {
                    v.settings_ui.drag = Some((x - v.modal_offset.0, y - v.modal_offset.1));
                } else if let Some((b, a)) = target {
                    v.settings_ui.pressed = Some(b);
                    v.pressed = Some(a);
                    v.focus = Some(a);
                }
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            WM_MOUSEMOVE => {
                let hot = v.settings_ui.close_box.contains(x, y);
                if v.settings_ui.close_hot != hot {
                    v.settings_ui.close_hot = hot;
                    self.dirty = true;
                }
                if let Some((dx, dy)) = v.settings_ui.drag {
                    v.modal_offset = (x - dx, y - dy);
                } else {
                    if let Some(a @ SetChoice(_)) = v.hit(x, y)
                        && v.dropdown.is_some()
                    {
                        v.settings_ui.keys = false;
                        v.focus = Some(a);
                    }
                    return false;
                }
            }
            WM_LBUTTONUP => {
                let button = v.pressed.take();
                let inside = v.settings_ui.pressed.take().is_some_and(|b| b.contains(x, y));
                v.settings_ui.drag = None;
                unsafe {
                    if GetCapture() == self.hwnd {
                        ReleaseCapture();
                    }
                }
                if let Some(a) = button
                    && inside
                    && v.hit(x, y) == Some(a)
                {
                    v.settings_command(a, save)
                }
            }
            WM_KILLFOCUS | WM_CANCELMODE | WM_CAPTURECHANGED => {
                v.discard_pointer();
                if msg != WM_CAPTURECHANGED {
                    v.dismiss_list()
                }
                return false;
            }
            WM_CLOSE if !self.closing => v.settings_command(CloseSettings, save),
            WM_SYSCOMMAND if wp as u32 & 0xfff0 == SC_CLOSE && !self.closing => v.settings_command(CloseSettings, save),
            WM_SYSCOMMAND if matches!(wp as u32 & 0xfff0, SC_MINIMIZE | SC_MAXIMIZE | SC_MOVE | SC_SIZE) => {
                return true;
            }
            _ => return false,
        }
        self.settings_applied(before);
        true
    }
}

// Render using physical child rectangles. WinForms rounds each bound relative
// to the dialog, not relative to the owner's origin. In particular its
// owner-drawn combo boxes reserve six physical pixels around each item.
#[derive(Clone, Copy)]
struct Layout {
    frame: Rect,
    header: Rect,
    caption_close: Rect,
    footer: Rect,
    dismiss: Rect,
    labels: [Rect; 2],
    fields: [Rect; 2],
    item_height: i32,
    scale: f32,
}
impl Layout {
    fn new(width: i32, height: i32, dpi: u32, offset: (i32, i32)) -> Self {
        let scale = dpi as f32 / 96.;
        let px = |n: i32| (n as f32 * scale).round_ties_even() as i32;
        let (w, h) = (px(410), px(259));
        let x = ((width - w) / 2 + px(218) / 3 + px(offset.0)).clamp(0, (width - w).max(0));
        let y = ((height - h) / 2 + px(offset.1)).clamp(0, (height - h).max(0));
        let inner = w - 2 * px(23);
        let field = |top| Rect(x + px(23), y + px(top), inner, px(24) + 6);
        let caption = |top| Rect(x + px(23), y + px(top), inner, px(20));
        let footer = Rect(x + 1, y + px(199), w - 2, px(59));
        Self {
            frame: Rect(x, y, w, h),
            header: Rect(x, y, w, px(35)),
            caption_close: Rect(x + w - px(34), y + px(2), px(26), px(30)),
            footer,
            dismiss: Rect(footer.0 + footer.2 - px(107), footer.1 + px(14), px(88), px(31)),
            labels: [caption(56), caption(121)],
            fields: [field(78), field(143)],
            item_height: px(24),
            scale,
        }
    }
    fn logical(&self, r: Rect) -> Rect {
        let d = |n: i32| (n as f32 / self.scale).round_ties_even() as i32;
        Rect(d(r.0), d(r.1), d(r.0 + r.2) - d(r.0), d(r.1 + r.3) - d(r.1))
    }
}
fn shade(c: &Canvas, w: i32, h: i32) {
    let mut graphics = null_mut();
    let mut brush = null_mut();
    // SAFETY: the owner DC is borrowed for this operation. Objects are
    // released before GDI draws the caption or any child control.
    unsafe {
        if GdipCreateFromHDC(c.dc, &mut graphics) == 0 {
            if GdipCreateSolidFill(0x26000000, &mut brush) == 0 {
                GdipFillRectangleI(graphics, brush.cast(), 0, 0, w, h);
                GdipDeleteBrush(brush.cast());
            }
            GdipDeleteGraphics(graphics);
        }
    }
}
pub(super) fn combo(c: &Canvas, b: Rect, k: f32, focused: bool, text: &str, px: i32, ink: u32) {
    let p = c.colors;
    let clip = c.clip(b);
    let border = match (focused, p.dark) {
        (true, true) => TEAL,
        (true, false) => 0x0063ff,
        (false, true) => p.border,
        (false, false) => 0xc3c8cd,
    };
    Shape::new(c, b.0, b.1, 1., border, k).round(
        [k / 2., k / 2., b.2 as f32 - k, b.3 as f32 - k],
        3. * k,
        Some(p.input),
        true,
    );
    let bounds = Rect(b.0 + (7. * k) as i32, b.1, b.2 - (30. * k) as i32, b.3);
    c.text(bounds, text, px, false, ink, LEFT);
    let arrow = Shape::new(c, b.0, b.1, 1., if p.dark { p.muted } else { 0x6a737c }, k);
    let x = b.2 as f32 - 13. * k;
    let y = b.3 as f32 / 2.;
    arrow.polyline(&[(x - 4. * k, y - 2. * k), (x, y + 2. * k), (x + 4. * k, y - 2. * k)]);
    drop(arrow);
    c.unclip(clip);
}
fn physical_color(id: SYS_COLOR_INDEX) -> u32 {
    rgb(unsafe { GetSysColor(id) })
}

fn clip_frame(c: &Canvas, Rect(x, y, w, h): Rect, radius: i32) {
    use windows_sys::Win32::Graphics::GdiPlus::{
        FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreatePath, GdipCreateRegionPath, GdipDeletePath,
        GdipDeleteRegion, GdipGetRegionHRgn,
    };
    // ControlRegions.ApplyRounded converts the very same local GDI+ arc
    // path into an HWND region. A GDI round-rect would trim different pixels.
    let d = (radius * 2) as f32;
    let (w, h) = (w as f32, h as f32);
    let mut path = null_mut();
    let mut region = null_mut();
    let mut clip = null_mut();
    let mut graphics = null_mut();
    unsafe {
        if GdipCreatePath(FillModeAlternate, &mut path) != 0 {
            return;
        }
        for (u, v, angle) in [(0., 0., 180.), (w - d, 0., 270.), (w - d, h - d, 0.), (0., h - d, 90.)] {
            GdipAddPathArc(path, u, v, d, d, angle, 90.);
        }
        GdipClosePathFigure(path);
        if GdipCreateRegionPath(path, &mut region) == 0 {
            if GdipCreateFromHDC(c.dc, &mut graphics) == 0 {
                GdipGetRegionHRgn(region, graphics, &mut clip);
                GdipDeleteGraphics(graphics);
            }
            GdipDeleteRegion(region);
        }
        GdipDeletePath(path);
        if !clip.is_null() {
            OffsetRgn(clip, x, y);
            ExtSelectClipRgn(c.dc, clip, RGN_AND);
            DeleteObject(clip);
        }
    }
}

impl View {
    pub fn settings(&mut self, c: &Canvas, w: i32, h: i32) {
        if self.focus.is_none() {
            self.focus = Some(self.dropdown.unwrap_or(CloseSettings));
        }
        self.areas.clear();
        let (width, height) = (c.scale(w), c.scale(h));
        let l = Layout::new(width, height, c.dpi, self.modal_offset);
        if self.modal_offset != (0, 0) && self.settings_ui.drag.is_none() {
            let origin = Layout::new(width, height, c.dpi, (0, 0)).frame;
            let delta = l.logical(Rect(l.frame.0 - origin.0, l.frame.1 - origin.1, 0, 0));
            self.modal_offset = (delta.0, delta.1);
        }
        shade(c, width, height);
        let px = |n: i32| c.scale(n);
        let font = (10.5 * c.dpi as f32 / 72.).round_ties_even() as i32;
        let title = (12.5 * c.dpi as f32 / 72.).round_ties_even() as i32;
        let p = c.colors;
        let canvas = Canvas::new(c.dc, 96, p);
        let d = &canvas;
        let Rect(x, y, fw, fh) = l.frame;
        let k = l.scale;
        let cap = 0x151e30;
        let close = l.caption_close;
        self.settings_ui.caption = l.logical(Rect(x, y, close.0 - x, l.header.3));
        // The clipped outline leaves the dimmed surface visible at corners.
        let saved = unsafe { SaveDC(d.dc) };
        if saved != 0 {
            clip_frame(d, l.frame, px(8));
        }
        d.fill(l.frame, p.canvas);
        d.fill(l.header, cap);
        let line = (k as i32).max(1);
        d.fill(Rect(x + 1, y + l.header.3 - line / 2, fw - 1, line), 0x50555e);
        d.text(Rect(x + px(14), y, close.0 - x, l.header.3), self.text("Settings"), title, true, WHITE, LEFT);
        Shape::new(d, x, y, 1., 0x999ea5, k).round(
            [0.6 * k, 0.6 * k, fw as f32 - 1.2 * k, fh as f32 - 1.2 * k],
            8. * k,
            None,
            true,
        );
        self.settings_ui.close_box = l.logical(close);
        let close_hover = self.pointer == Some(CloseSettings) && self.settings_ui.close_hot;
        if close_hover {
            d.fill(close, 0x263244)
        }
        let s = px(18);
        d.glyph(Rect(close.0 + (close.2 - s) / 2, close.1 + (close.3 - s) / 2, s, s), "Close", WHITE);
        for (i, (field, key)) in [(Appearance, "Theme"), (Locale, "Language")].into_iter().enumerate() {
            let mut label = l.labels[i];
            let measured = d.measure(self.text(key), font, false, label.2).1;
            label.1 += label.3 / 2 - measured / 2;
            label.3 = measured;
            d.text(label, self.text(key), font, false, if p.dark { p.muted } else { 0x5c6977 }, WRAP);
            let name = option_name(self.language, field, current(self.prefs, field));
            combo(d, l.fields[i], k, self.settings_field() == Some(field), name, font, if p.dark { p.text } else { 0 });
            self.areas.push((l.logical(l.fields[i]), field));
        }
        let foot = l.footer;
        d.fill(foot, p.surface);
        d.fill(Rect(foot.0, foot.1, foot.2, 1), if p.dark { 0x545454 } else { 0xccd5dd });
        let button = l.dismiss;
        let hover = self.pointer == Some(CloseSettings) && !close_hover;
        let fill = match (hover, self.pressed) {
            (true, Some(CloseSettings)) => 0x005f66,
            (true, _) => 0x00a5b3,
            _ => TEAL,
        };
        let focused = self.focus == Some(CloseSettings);
        let clip = d.clip(button);
        Shape::new(d, button.0, button.1, 1., 0x087f83, k).round(
            [0.75, 0.75, button.2 as f32 - 1.5, button.3 as f32 - 1.5],
            6. * k,
            Some(fill),
            focused,
        );
        d.text(button.inset(4, 0), self.text("Close"), font, false, WHITE, CENTER);
        if focused && self.settings_ui.keys {
            unsafe {
                DrawFocusRect(d.dc, &button.inset(5, 5).scaled(96));
            }
        }
        d.unclip(clip);
        if saved != 0 {
            unsafe {
                RestoreDC(d.dc, saved);
            }
        }
        self.areas.push((l.logical(button), CloseSettings));
        self.areas.push((l.logical(close), CloseSettings));
        if let Some(field @ (Appearance | Locale)) = self.dropdown {
            let field_box = l.fields[usize::from(field == Locale)];
            let row = l.item_height;
            let total = row * options(field) as i32 + 2;
            let bottom = field_box.1 + field_box.3;
            let top = if bottom + total <= height { bottom } else { (field_box.1 - total).max(0) };
            let list = Rect(field_box.0, top, field_box.2, total);
            d.fill(list, physical_color(COLOR_WINDOWFRAME));
            let selected = self.highlighted(field);
            for i in 0..options(field) {
                let b = Rect(list.0 + 1, top + 1 + row * i as i32, list.2 - 2, row);
                let current = i == selected;
                let (bg, fg) = if current {
                    (physical_color(COLOR_HIGHLIGHT), physical_color(COLOR_HIGHLIGHTTEXT))
                } else if p.dark {
                    (p.input, p.text)
                } else {
                    (physical_color(COLOR_WINDOW), physical_color(COLOR_WINDOWTEXT))
                };
                d.fill(b, bg);
                d.text(b.inset(px(3), 0), option_name(self.language, field, i), font, false, fg, LEFT);
                if current && self.settings_ui.keys {
                    unsafe {
                        DrawFocusRect(d.dc, &b.scaled(96));
                    }
                }
                self.areas.push((l.logical(b), SetChoice(i)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        accessibility::tests::test_view,
        draw::{Drawing, Palette},
    };

    #[test]
    fn language_type_ahead_distinguishes_english_and_spanish() {
        let mut v = test_view();
        v.settings_command(Action::Settings, false);
        v.settings_command(Locale, false);
        v.settings_key(VK_E, false, false, false);
        v.settings_char('e' as u16, false);
        assert_eq!(v.focus, Some(SetChoice(1)));
        v.settings_key(VK_S, false, false, false);
        v.settings_char('s' as u16, false);
        assert_eq!(v.focus, Some(SetChoice(3)));
        v.settings_key(VK_ESCAPE, false, false, false);
        assert!(v.settings_ui.prefix.is_empty());
    }

    #[test]
    fn tab_order_popup_cancel_accept_and_original_preference_files() {
        let mut v = test_view();
        let root = std::env::temp_dir().join(format!("rd-settings-fixture-{}", uuid::Uuid::new_v4()));
        v.root = root.clone();
        v.settings_command(Action::Settings, true);
        assert!(v.modal);
        assert_eq!(v.focus, Some(CloseSettings));
        v.settings_key(VK_TAB, false, false, true);
        assert_eq!(v.focus, Some(Appearance));
        v.settings_key(VK_DOWN, false, true, true);
        v.settings_key(VK_END, false, false, true);
        assert_eq!(v.focus, Some(SetChoice(2)));
        v.settings_key(VK_ESCAPE, false, false, true);
        assert!(v.modal && v.dropdown.is_none());
        assert_eq!(v.prefs.theme, Theme::System);
        assert!(!root.exists());
        v.settings_key(VK_END, false, false, true);
        assert_eq!(v.prefs.theme, Theme::Dark);
        v.settings_key(VK_TAB, false, false, true);
        v.settings_key(VK_F4, false, false, true);
        v.settings_char('F' as u16, true);
        v.settings_key(VK_RETURN, false, false, true);
        assert_eq!(v.prefs.language, Language::French);
        assert_eq!(v.language, Language::French);
        assert!(v.modal && v.dropdown.is_none());
        v.settings_key(VK_TAB, true, false, true);
        assert_eq!(v.focus, Some(Appearance));
        v.settings_key(VK_ESCAPE, false, false, true);
        assert!(!v.modal);
        let saved = Preferences::load(&root);
        assert_eq!(saved.theme, Theme::Dark);
        assert_eq!(saved.language, Language::French);
        v.settings_command(Action::Settings, false);
        v.settings_key(VK_TAB, true, false, false);
        v.settings_key(VK_END, false, false, false);
        v.settings_key(VK_RETURN, false, false, false);
        assert!(!v.modal);
        assert_eq!(v.prefs.language, Language::Spanish);
        assert_eq!(Preferences::load(&root).language, Language::French);
        for file in ["language.json", "theme.txt"] {
            std::fs::remove_file(root.join(file)).unwrap();
        }
        // A failed save still applies immediately, with localised feedback.
        v.root = root.join("file");
        std::fs::write(&v.root, b"").unwrap();
        v.settings_command(Action::Settings, true);
        v.settings_command(Appearance, true);
        v.settings_command(SetChoice(1), true);
        assert_eq!(v.prefs.theme, Theme::Light);
        assert_eq!(v.status.preference_notice, Some("ThemeSaveFailed"));
        std::fs::remove_file(&v.root).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn original_dpi_layout_palette_and_isolated_modal_hit_boxes() {
        let _drawing = Drawing::start().unwrap();
        for dpi in [96u32, 120, 144] {
            for dark in [false, true] {
                let mut v = test_view();
                v.settings_command(Action::Settings, false);
                v.prefs.theme = if dark { Theme::Dark } else { Theme::System };
                v.language = match dpi {
                    96 => Language::English,
                    120 => Language::French,
                    _ => Language::Spanish,
                };
                v.prefs.language = if dpi == 96 { Language::System } else { v.language };
                let (w, h) = (1024i32, 720i32);
                let (width, height) = (w * dpi as i32 / 96, h * dpi as i32 / 96);
                let l = Layout::new(width, height, dpi, (0, 0));
                assert_eq!(
                    (l.frame.2, l.frame.3, l.fields[0].3),
                    match dpi {
                        96 => (410, 259, 30),
                        120 => (512, 324, 36),
                        _ => (615, 388, 42),
                    }
                );
                // No application window or real desktop. Paint into a memory
                // bitmap with synthetic English/French/Spanish preferences.
                unsafe {
                    let dc = CreateCompatibleDC(null_mut());
                    assert!(!dc.is_null());
                    let mut info = BITMAPINFO::default();
                    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                    info.bmiHeader.biPlanes = 1;
                    info.bmiHeader.biBitCount = 32;
                    info.bmiHeader.biWidth = width;
                    info.bmiHeader.biHeight = -height;
                    let mut pixels = null_mut();
                    let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0);
                    assert!(!bitmap.is_null() && !pixels.is_null());
                    let old = SelectObject(dc, bitmap);
                    let c = Canvas::new(dc, dpi, Palette::new(dark));
                    c.fill(Rect(0, 0, w, h), WHITE);
                    v.settings(&c, w, h);
                    GdiFlush();
                    let pixel = |x: i32, y: i32| *pixels.cast::<u32>().add((width * y + x) as usize) & 0xffffff;
                    assert_eq!(pixel(l.frame.0 + 12, l.frame.1 + 9), 0x151e30);
                    assert_eq!(pixel(l.frame.0 + 10, l.frame.1 + 100), c.colors.canvas);
                    assert_eq!(pixel(l.footer.0 + 10, l.footer.1 + 10), c.colors.surface);
                    assert_eq!(pixel(5, 5), 0xd9d9d9);
                    assert_eq!(v.areas.len(), 4);
                    let b = l.logical(l.fields[0]);
                    assert_eq!(v.hit(b.0 + 5, b.1 + 5), Some(Appearance));
                    v.settings_command(Locale, false);
                    v.settings(&c, w, h);
                    assert_eq!(v.areas.len(), 8);
                    let (b, a) = v.areas.last().copied().unwrap();
                    assert_eq!(a, SetChoice(3));
                    assert_eq!(v.hit(b.0 + 2, b.1 + 2), Some(a));
                    drop(c);
                    SelectObject(dc, old);
                    DeleteObject(bitmap);
                    DeleteDC(dc);
                }
            }
        }
    }
}
