//! Add a phone, matching the existing PhoneEnrollmentDialog pages. All relay
//! work is off the UI thread. A successful scan only reveals the comparison
//! digits. The Confirm button on that new page is the sole approval path.
use crate::{App, Event, clipboard, devices::shade, draw::*, model::*};
use rd_controller::{PhoneMatch, PhonePairing, PhoneQr};
use std::{
    io,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect},
    UI::Input::KeyboardAndMouse::*,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhoneAction {
    Close,
    Code,
    Claim,
    Renew,
    Share,
    Back,
    Copy,
    Controller,
    Cancel,
    Confirm,
}
use PhoneAction::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Job {
    #[default]
    Idle,
    Invite,
    Poll,
    Claim,
    Approve,
}
enum Response {
    Invitation(io::Result<PhoneQr>),
    Match(io::Result<Option<PhoneMatch>>),
    Confirmed(io::Result<()>),
}
pub struct PhoneResult(u64, Response);

#[derive(Default)]
struct Digits {
    text: String,
    caret: usize,
    anchor: usize,
}
impl Digits {
    fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }
    fn select(&mut self, to: usize, extend: bool) {
        self.caret = to.min(self.text.len());
        if !extend {
            self.anchor = self.caret;
        }
    }
    fn selected(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    fn replace(&mut self, s: &str) {
        let span = self.selected();
        if s.len() > 6
            || !s.bytes().all(|c| c.is_ascii_digit())
            || self.text.len() - span.len() + s.len() > 6
        {
            return;
        }
        let end = span.start + s.len();
        self.text.replace_range(span, s);
        self.select(end, false);
    }
    fn shown_before(&self, n: usize) -> String {
        let prefix = &self.text[..n.min(self.text.len())];
        if prefix.len() >= 3 {
            format!("{} {}", &prefix[..3], &prefix[3..])
        } else {
            prefix.to_owned()
        }
    }
    fn erase(&mut self, back: bool) {
        if self.selected().is_empty() {
            self.select(
                if back {
                    self.caret.saturating_sub(1)
                } else {
                    self.caret + 1
                },
                true,
            )
        }
        self.replace("");
    }
}

#[derive(Default)]
pub struct Phone {
    revision: u64,
    attempt: Option<PhonePairing>,
    installer: bool,
    qr: Option<PhoneQr>,
    next_poll: Option<Instant>,
    remaining: i64,
    matched: Option<PhoneMatch>,
    controller: bool,
    expired: bool,
    code: Digits,
    copied: bool,
    error: &'static str,
    job: Job,
}

impl Phone {
    pub(crate) fn controller_checked(&self) -> bool {
        self.controller
    }

    fn start(&mut self, job: Job) -> u64 {
        self.revision = self.revision.wrapping_add(1);
        self.job = job;
        self.revision
    }
    fn expire(&mut self) {
        self.controller = false;
        self.expired = true;
        self.error = "PhoneExpired";
    }
    fn ready(&self, a: PhoneAction) -> bool {
        if self.attempt.is_none() || self.job == Job::Approve {
            return false;
        }
        match a {
            Close => true,
            Cancel => self.matched.is_some(),
            Confirm | Controller => self.matched.as_ref().is_some_and(|m| {
                !self.expired && !m.expired() && (a == Confirm || m.offers_controller())
            }),
            Share | Code => self.matched.is_none() && !self.installer,
            Claim => {
                self.matched.is_none()
                    && !self.installer
                    && matches!(self.job, Job::Idle | Job::Poll)
            }
            Copy => self.installer && self.qr.as_ref().is_some_and(|q| q.remaining() > 0),
            Back => self.installer,
            Renew => self.matched.is_none() && self.qr.is_none() && self.job == Job::Idle,
        }
    }
    fn dismiss(&mut self) {
        if let Some(attempt) = self.attempt.take() {
            attempt.cancel();
        }
        let revision = self.revision.wrapping_add(1);
        *self = Self::default();
        self.revision = revision;
    }
}
impl Drop for Phone {
    fn drop(&mut self) {
        if let Some(tx) = self.attempt.take() {
            tx.cancel();
        }
    }
}

impl App {
    fn phone_focus(&mut self, focus: PhoneAction) {
        self.view.pressed = None;
        self.view.pointer = None;
        self.view.areas.clear();
        self.view.focus = Some(Action::Phone(focus));
        self.dirty = true;
    }
    fn phone_begin(&mut self, installer: bool) {
        let Some(client) = &self.controller else {
            return;
        };
        let attempt = client.phone_pairing(installer);
        let p = &mut self.view.phone;
        p.dismiss();
        p.attempt = Some(attempt.clone());
        p.installer = installer;
        let id = p.start(Job::Invite);
        self.phone_focus(if installer { Back } else { Code });
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = attempt.invite();
            let _ = tx.send(Event::Phone(PhoneResult(id, Response::Invitation(result))));
        });
    }
    pub fn close_phone(&mut self) {
        if self.view.phone.attempt.is_none() {
            return;
        }
        self.view.phone.dismiss();
        self.view.areas.clear();
        self.view.focus = Some(Action::AddPhone);
        self.view.pointer = None;
        self.view.pressed = None;
        self.dirty = true;
    }
    pub fn phone_tick(&mut self) {
        if !self.view.phone_modal() {
            return;
        }
        if self.closing
            || self.view.page != Page::Connection
            || !self.view.can_control
            || self.view.status.connected
            || self.view.status.connecting
            || self.playback.is_some()
        {
            self.close_phone();
            return;
        }
        let p = &mut self.view.phone;
        if let Some(m) = &p.matched {
            if !p.expired && p.job != Job::Approve && m.expired() {
                p.expire();
                self.dirty = true;
            }
            return;
        }
        let Some(qr) = &p.qr else {
            return;
        };
        let left = qr.remaining();
        if left != p.remaining {
            p.remaining = left;
            self.dirty = true;
        }
        if p.job != Job::Idle {
            return;
        }
        if left == 0 {
            p.qr = None;
            self.dirty = true;
        }
        // A scan immediately before expiration can still be awaiting confirmation.
        if p.installer || (left > 0 && p.next_poll.is_some_and(|t| Instant::now() < t)) {
            return;
        }
        let Some(attempt) = p.attempt.clone() else {
            return;
        };
        let id = p.start(Job::Poll);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = attempt.poll();
            let _ = tx.send(Event::Phone(PhoneResult(id, Response::Match(result))));
        });
    }
    pub fn phone_reply(&mut self, PhoneResult(id, result): PhoneResult) {
        let p = &mut self.view.phone;
        if p.attempt.is_none() || id != p.revision {
            return;
        }
        let job = std::mem::take(&mut p.job);
        p.next_poll = Some(Instant::now() + Duration::from_millis(1800));
        match result {
            Response::Invitation(Ok(qr)) => {
                p.remaining = qr.remaining();
                p.qr = Some(qr);
            }
            Response::Invitation(Err(_)) => p.error = "PhoneRequestFailed",
            Response::Match(Ok(Some(m))) => {
                p.error = "";
                p.qr = None;
                p.code = Digits::default();
                p.controller = false;
                if m.expired() {
                    p.expire();
                }
                p.matched = Some(m);
                // Disarm clicks and keystrokes from the old page. Confirm
                // must never be the default after submitting a six-digit code.
                self.phone_focus(Cancel);
            }
            Response::Match(Ok(None)) => {}
            Response::Match(Err(e)) => {
                let stale = e.kind() == io::ErrorKind::NotFound;
                if job == Job::Claim {
                    p.error = if stale {
                        "PhoneInvalidCode"
                    } else {
                        "PhoneRequestFailed"
                    };
                    p.code.select_all();
                    self.phone_focus(Code);
                } else {
                    p.qr = None;
                    if !stale {
                        p.error = "PhoneRequestFailed";
                    }
                }
            }
            Response::Confirmed(Ok(())) => {
                let Some(m) = p.matched.as_ref() else {
                    return;
                };
                let name = m.name().to_owned();
                self.close_phone();
                self.view.status.message = self.view.text("PhoneApproved").replace("{0}", &name);
                self.next_refresh = Instant::now();
            }
            Response::Confirmed(Err(e)) => {
                p.controller = false;
                if e.kind() == io::ErrorKind::NotFound {
                    p.expire();
                } else {
                    p.error = "PhoneRequestFailed";
                }
                self.phone_focus(Cancel);
            }
        }
        self.dirty = true;
    }
    pub fn phone_action(&mut self, a: Action) {
        if self.isolated
            || self.closing
            || self.installed_busy
            || self.view.page != Page::Connection
            || self.view.modal
            || !self.view.can_control
            || self.view.status.connected
            || self.view.status.connecting
            || self.view.status.ending
            || self.playback.is_some()
        {
            return;
        }
        if a == Action::AddPhone && !self.view.phone_modal() && !self.view.device_modal() {
            self.phone_begin(false);
            return;
        }
        let Action::Phone(a) = a else {
            return;
        };
        let p = &mut self.view.phone;
        if !p.ready(a) {
            return;
        }
        self.dirty = true;
        self.view.focus = Some(Action::Phone(a));
        match a {
            Close | Cancel => self.close_phone(),
            Renew | Share | Back => {
                let installer = a == Share || a == Renew && p.installer;
                self.phone_begin(installer)
            }
            Copy => {
                if let Some(link) = p.qr.as_ref().and_then(PhoneQr::installer_link) {
                    p.copied = clipboard::write_text(self.hwnd, link).is_ok();
                    p.error = if p.copied { "" } else { "PhoneRequestFailed" };
                }
            }
            Code => p.code.select(p.code.text.len(), false),
            Controller => p.controller = !p.controller,
            Claim => {
                if p.code.text.len() != 6 {
                    p.error = "PhoneInvalidCode";
                    self.view.focus = Some(Action::Phone(Code));
                    return;
                }
                let Some(attempt) = p.attempt.clone() else {
                    return;
                };
                let code = p.code.text.clone();
                p.error = "";
                let id = p.start(Job::Claim);
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let reply = attempt.claim(&code).map(Some);
                    let _ = tx.send(Event::Phone(PhoneResult(id, Response::Match(reply))));
                });
            }
            Confirm => {
                let Some(m) = p.matched.clone() else {
                    return;
                };
                let control = p.controller;
                p.error = "";
                let id = p.start(Job::Approve);
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let reply = m.confirm(control);
                    let _ = tx.send(Event::Phone(PhoneResult(id, Response::Confirmed(reply))));
                });
            }
        }
    }

    pub fn phone_key(&mut self, k: u16) -> bool {
        if !self.view.phone_modal() {
            return false;
        }
        self.dirty = true;
        let p = &mut self.view.phone;
        let focus = match self.view.focus {
            Some(Action::Phone(a)) => Some(a),
            _ => None,
        };
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        if k == VK_ESCAPE {
            if p.ready(Close) {
                self.close_phone();
            }
        } else if k == VK_TAB {
            let mut active = Vec::new();
            for a in [
                Code, Claim, Renew, Share, Back, Copy, Controller, Cancel, Confirm,
            ] {
                if p.ready(a) {
                    active.push(a);
                }
            }
            if !active.is_empty() {
                let n = active.len();
                let next = active
                    .iter()
                    .position(|&a| Some(a) == focus)
                    .map(|i| (i + if shift { n - 1 } else { 1 }) % n)
                    .unwrap_or(if shift { n - 1 } else { 0 });
                self.view.focus = Some(Action::Phone(active[next]));
                if active[next] == Code {
                    p.code.select_all();
                }
            }
        } else if let Some(a) = focus
            && matches!(k, VK_RETURN | VK_SPACE)
        {
            if a != Code {
                self.phone_action(Action::Phone(a));
            } else if k == VK_RETURN {
                self.phone_action(Action::Phone(Claim));
            }
        } else if focus == Some(Code) && p.ready(Code) && p.job != Job::Claim {
            let d = &mut p.code;
            match k {
                VK_A if ctrl => d.select_all(),
                VK_V if ctrl => {
                    if let Ok(text) = clipboard::read_text(self.hwnd)
                        && text.len() <= 16
                    {
                        let value = text.trim().replace(' ', "");
                        if !value.is_empty() {
                            d.replace(&value);
                        }
                    }
                }
                VK_HOME => d.select(0, shift),
                VK_END => d.select(d.text.len(), shift),
                VK_LEFT => d.select(d.caret.saturating_sub(1), shift),
                VK_RIGHT => d.select(d.caret + 1, shift),
                VK_BACK => d.erase(true),
                VK_DELETE => d.erase(false),
                _ => {}
            }
        }
        true
    }
    pub fn phone_char(&mut self, k: u16) -> bool {
        if !self.view.phone_modal() {
            return false;
        }
        let p = &mut self.view.phone;
        if self.view.focus == Some(Action::Phone(Code))
            && p.ready(Code)
            && p.job != Job::Claim
            && let Ok(digit) = u8::try_from(k)
            && digit.is_ascii_digit()
        {
            p.code.replace(&(digit as char).to_string());
            self.dirty = true;
        }
        true
    }
}

fn symbol(c: &Canvas, b: Rect, key: &str, color: Color) {
    match key {
        "Verified" => {
            let g = Shape::icon(c, b, color, 1.5);
            g.chain(&[(7, 12), (10, 15), (17, 8)]);
            g.chain(&[
                (12, 2),
                (21, 6),
                (20, 16),
                (17, 20),
                (12, 23),
                (7, 20),
                (4, 16),
                (3, 6),
                (12, 2),
            ]);
        }
        "Clock" => {
            let g = Shape::icon(c, b, color, 1.5);
            g.ellipse(2., 2., 20., 20.);
            g.chain(&[(12, 6), (12, 12), (16, 15)]);
        }
        "Share" => {
            let g = Shape::icon(c, b, color, 1.5);
            g.ellipse(2., 9.5, 5., 5.);
            g.ellipse(17., 2., 5., 5.);
            g.ellipse(17., 17., 5., 5.);
            g.line(7., 11., 17., 6.);
            g.line(7., 13., 17., 18.);
        }
        "Lock" => {
            let g = Shape::icon(c, b, color, 1.5);
            g.round([4., 10., 16., 12.], 1.5, None, true);
            g.arc([7., 2., 10., 10.], 180., 180.);
            g.line(7., 7., 7., 10.);
            g.line(17., 7., 17., 10.);
        }
        _ => c.glyph(b, key, color),
    }
}
fn qr_image(c: &Canvas, area: Rect, q: &PhoneQr) {
    c.fill(area, WHITE);
    let b = area.scaled(c.dpi);
    let side = q.side();
    let x = |n: i32| b.left + n * (b.right - b.left) / side;
    let y = |n: i32| b.top + n * (b.bottom - b.top) / side;
    // Fill each run at device-pixel boundaries. Integer DIP scaling can erase
    // adjacent modules or create seams on a fractional-DPI display.
    unsafe {
        let brush = CreateSolidBrush(0);
        if brush.is_null() {
            return;
        }
        for row in 0..side {
            let mut col = 0;
            while col < side {
                if !q.dark(col, row) {
                    col += 1;
                    continue;
                }
                let first = col;
                while col < side && q.dark(col, row) {
                    col += 1;
                }
                FillRect(
                    c.dc,
                    &RECT {
                        left: x(first),
                        right: x(col),
                        top: y(row),
                        bottom: y(row + 1),
                    },
                    brush,
                );
            }
        }
        DeleteObject(brush);
    }
}

struct Dialog<'a> {
    c: &'a Canvas,
    dpi: u32,
    x: i32,
    y: i32,
    scale: f32,
    bg: Color,
    text: Color,
    muted: Color,
    line: Color,
    error: Color,
}
impl Dialog<'_> {
    fn p(&self, n: i32) -> i32 {
        (n as f32 * self.scale).round_ties_even() as i32
    }
    fn r(&self, b: Rect) -> Rect {
        Rect(
            self.x + self.p(b.0),
            self.y + self.p(b.1),
            self.p(b.2),
            self.p(b.3),
        )
    }
    fn fit(&self, text: &str, px: i32, width: i32, bold: bool) -> i32 {
        // The managed TextRenderer converts GraphicsUnit.Pixel to points
        // and back using single precision before rounding up to a GDI font.
        // At 125% DPI that round-trip can add one device pixel.
        let dpi = self.dpi as f32;
        let rendered = |n: i32| ((n as f32 / (dpi / 72.)) * dpi / 72.).ceil() as i32;
        let mut size = self.p(px);
        while size > self.p(px * 7 / 10) && self.c.measure(text, rendered(size), bold, 0).0 > width
        {
            size -= 1;
        }
        rendered(size).max(1)
    }
    fn label(&self, b: Rect, text: &str, px: i32, bold: bool, color: Color, alignment: u32) {
        if text.is_empty() {
            return;
        }
        let mut r = self.r(b);
        let wrap = alignment == WRAP;
        let font = self.fit(text, px, if wrap { r.2 * 3 } else { r.2 }, bold);
        if wrap {
            let delta = (r.3 - self.c.measure(text, font, bold, r.2).1).max(0) / 2;
            r.1 += delta;
            r.3 -= delta;
        }
        self.c.text(r, text, font, bold, color, alignment);
    }
    fn icon(&self, key: &str, x: i32, y: i32, s: i32, color: Color) {
        let ink = if !self.c.colors.dark {
            color
        } else if color == self.muted {
            self.c.colors.muted
        } else {
            self.c.colors.text
        };
        symbol(self.c, self.r(Rect(x, y, s, s)), key, ink)
    }
    fn button(
        &self,
        v: &mut View,
        a: PhoneAction,
        b: Rect,
        key: &'static str,
        primary: bool,
        icon: &str,
    ) {
        let enabled = v.phone.ready(a);
        let action = Action::Phone(a);
        let r = self.r(b);
        let hovered = v.pointer == Some(action);
        let focused = v.focus == Some(action);
        if enabled {
            v.areas.push((r, action));
        }
        let fill = if !enabled {
            if self.c.colors.dark {
                0x333333
            } else {
                0xeef2f5
            }
        } else if v.pressed == Some(action) {
            if primary {
                0x00848f
            } else {
                self.c.colors.selected
            }
        } else if hovered {
            if primary {
                0x08adba
            } else {
                self.c.colors.input
            }
        } else if primary {
            0x009fad
        } else {
            self.bg
        };
        let outline = if focused {
            Some(0x087f83)
        } else if !primary {
            Some(self.muted)
        } else {
            None
        };
        let ink = if !enabled {
            self.muted
        } else if primary {
            WHITE
        } else {
            self.text
        };
        let unit = self.dpi as f32 / 96.;
        let clip = self.c.clip(r);
        Shape::new(self.c, r.0, r.1, 1., outline.unwrap_or(fill), unit).round(
            [0.75, 0.75, r.2 as f32 - 1.5, r.3 as f32 - 1.5],
            6. * unit,
            Some(fill),
            outline.is_some(),
        );
        self.c.unclip(clip);
        let text = v.text(key);
        let gap = if icon.is_empty() {
            0
        } else {
            (32. * unit) as i32
        };
        let size = self.fit(
            text,
            32,
            self.p(b.2 - if icon.is_empty() { 34 } else { 87 }),
            false,
        );
        if !icon.is_empty() {
            let width = self.c.measure(text, size, false, 0).0;
            symbol(
                self.c,
                Rect(
                    r.0 + ((r.2 - width - gap) / 2 - 4).max(4),
                    r.1,
                    gap - 6,
                    r.3,
                ),
                icon,
                ink,
            );
        }
        // TextRenderer centers the measured line box, including when its
        // height is odd and the button's height is even.
        let height = self.c.measure(text, size, false, 0).1;
        self.c.text(
            Rect(
                r.0 + gap + 4,
                r.1 + r.3 / 2 - height / 2,
                r.2 - gap - 8,
                height,
            ),
            text,
            size,
            false,
            ink,
            CENTER,
        );
    }
    fn code(&self, v: &mut View) {
        let r = self.r(Rect(437, 369, 373, 86));
        let focused = v.focus == Some(Action::Phone(Code));
        v.areas.push((r, Action::Phone(Code)));
        let border = if focused {
            TEAL
        } else if self.c.colors.dark {
            self.c.colors.border
        } else {
            0xc8d5e5
        };
        Shape::new(self.c, r.0, r.1, 1., border, 1.).round(
            [0., 0., r.2 as f32 - 1., r.3 as f32 - 1.],
            4.,
            Some(self.bg),
            true,
        );
        let f = self.fit("482 917", 46, self.p(300), false);
        let d = &v.phone.code;
        let line = r.inset(12, 0);
        let offset = |i: usize| line.0 + self.c.measure(&d.shown_before(i), f, false, 0).0;
        let mut selection = None;
        if focused {
            let range = d.selected();
            let start = offset(range.start);
            let area = Rect(
                start,
                line.1 + (line.3 - f) / 2 - 1,
                (offset(range.end) - start).max(1),
                f + 2,
            );
            if !range.is_empty() {
                selection = Some(area);
            }
            self.c.fill(
                area,
                if range.is_empty() {
                    self.text
                } else {
                    self.c.colors.selected
                },
            );
        }
        self.c.text(
            line,
            &d.shown_before(d.text.len()),
            f,
            false,
            self.text,
            LEFT,
        );
        if let Some(area) = selection {
            let clip = self.c.clip(area);
            self.c
                .text(line, &d.shown_before(d.text.len()), f, false, WHITE, LEFT);
            self.c.unclip(clip);
        }
    }
}

impl View {
    pub fn phone_modal(&self) -> bool {
        self.phone.attempt.is_some()
    }
    pub fn draw_phone(&mut self, c: &Canvas, w: i32, h: i32) {
        if !self.phone_modal() {
            return;
        }
        self.areas.clear();
        shade(c, w, h);
        // WinForms lays out this dialog in device pixels at 144 design DPI.
        // Avoid rounding a label, font or QR module twice at 125% or 150%.
        let pixels = Canvas::new(c.dc, 96, c.colors);
        self.draw_phone_pixels(&pixels, c.scale(w), c.scale(h), c.dpi);
        let dip = |n: i32| (n as f64 * 96. / c.dpi as f64).round_ties_even() as i32;
        for (r, _) in &mut self.areas {
            *r = Rect(
                dip(r.0),
                dip(r.1),
                dip(r.0 + r.2) - dip(r.0),
                dip(r.1 + r.3) - dip(r.1),
            );
        }
    }

    fn draw_phone_pixels(&mut self, c: &Canvas, w: i32, h: i32, dpi: u32) {
        let matched = self.phone.matched.clone();
        let confirmation = matched.is_some();
        let installer = self.phone.installer;
        let option = matched.as_ref().is_some_and(PhoneMatch::offers_controller);
        let height = if option { 961 } else { 834 };
        let scale = (dpi as f32 / 144.)
            .min((w - 24) as f32 / 848.)
            .min((h - 24) as f32 / 961.)
            .max(0.01);
        let dark = c.colors.dark;
        let d = Dialog {
            c,
            dpi,
            scale,
            x: (w - (848. * scale).round_ties_even() as i32) / 2,
            y: (h - (height as f32 * scale).round_ties_even() as i32) / 2,
            bg: if dark { 0x222222 } else { WHITE },
            text: if dark { 0xfafafa } else { 0x172833 },
            muted: if dark { 0xbebebe } else { 0x556473 },
            line: if dark { 0x5a5a5a } else { 0xc3cdd7 },
            error: if dark { 0xffa49b } else { 0xb22222 },
        };
        {
            let g = Shape::new(c, d.x, d.y, 1., d.line, (1.6 * scale).max(1.));
            let footer = d.p(if option { 798 } else { 687 }) as f32;
            g.round(
                [0.8, 0.8, d.p(848) as f32 - 1.6, d.p(height) as f32 - 1.6],
                d.p(17) as f32,
                Some(d.bg),
                true,
            );
            g.line(
                d.p(28) as f32,
                d.p(135) as f32,
                d.p(818) as f32,
                d.p(135) as f32,
            );
            g.line(d.p(26) as f32, footer, d.p(821) as f32, footer);
            if !confirmation && !installer {
                g.line(
                    d.p(392) as f32,
                    d.p(167) as f32,
                    d.p(392) as f32,
                    d.p(657) as f32,
                );
            }
        }
        let (header, icon) = if confirmation {
            ("PhoneConfirm", "Verified")
        } else if installer {
            ("PhoneShareInstaller", "Download")
        } else {
            ("PhoneAdd", "AddPhone")
        };
        d.icon(icon, 40, 32, 70, d.text);
        d.label(
            Rect(140, 27, 619, 80),
            self.text(header),
            48,
            true,
            d.text,
            LEFT,
        );
        let close = d.r(Rect(770, 28, 54, 54));
        if self.phone.ready(Close) {
            self.areas.push((close, Action::Phone(Close)));
            if self.pointer == Some(Action::Phone(Close)) {
                c.round(close, 5., c.colors.input, None);
            }
        }
        c.glyph(
            close.inset(8, 8),
            "Close",
            if self.phone.ready(Close) {
                d.text
            } else {
                d.muted
            },
        );
        let error = if self.phone.error.is_empty() {
            ""
        } else {
            self.text(self.phone.error)
        };
        if let Some(m) = matched {
            d.icon("Phone", 181, 176, 111, d.text);
            d.label(Rect(313, 169, 501, 74), m.name(), 48, true, d.text, LEFT);
            let role = if self.phone.controller {
                "PhoneController"
            } else {
                "PhoneReceiveOnly"
            };
            d.label(
                Rect(316, 237, 498, 54),
                self.text(role),
                32,
                false,
                d.muted,
                LEFT,
            );
            d.label(
                Rect(28, 320, 792, 74),
                self.text("PhoneCheckDigits"),
                32,
                false,
                d.text,
                CENTER,
            );
            d.label(
                Rect(17, 368, 814, 192),
                &m.digits(),
                139,
                true,
                d.text,
                CENTER,
            );
            let notice = self.text("PhoneNoSharing");
            let font = d.fit(notice, 30, d.p(595), false);
            let span = c.measure(notice, font, false, 0).0.min(d.p(595));
            let x = d.x + (d.p(848) + d.p(54) - span) / 2;
            c.text(
                Rect(x, d.y + d.p(550), span + 1, d.p(77)),
                notice,
                font,
                false,
                d.muted,
                LEFT,
            );
            symbol(
                c,
                Rect(x - d.p(66), d.y + d.p(565), d.p(44), d.p(44)),
                "Lock",
                if dark { c.colors.muted } else { d.muted },
            );
            if option {
                let b = d.r(Rect(118, 647, 655, 86));
                let action = Action::Phone(Controller);
                let enabled = self.phone.ready(Controller);
                if enabled {
                    self.areas.push((b, action));
                }
                if self.focus == Some(action) {
                    c.round(b, 4., d.bg, Some(0x087f83));
                }
                let ink = if enabled { d.text } else { d.muted };
                let check = self.phone.controller;
                Shape::new(
                    c,
                    b.0,
                    b.1,
                    d.scale,
                    if check { TEAL } else { d.muted },
                    2.3,
                )
                .round([1., 25., 36., 36.], 5., check.then_some(TEAL), true);
                if check {
                    let g = Shape::new(c, b.0, b.1, d.scale, WHITE, 3.);
                    g.chain(&[(9, 43), (16, 50), (29, 36)]);
                }
                for (key, dy, px, color) in [
                    ("PhoneAllowControl", 2, 31, ink),
                    ("PhoneReplacesController", 38, 25, d.muted),
                ] {
                    let text = self.text(key);
                    let label = Rect(b.0 + d.p(62), b.1 + d.p(dy), d.p(590), d.p(44));
                    c.text(
                        label,
                        text,
                        d.fit(text, px, label.2, false),
                        false,
                        color,
                        LEFT,
                    );
                }
            }
            let extra = if option { 115 } else { 0 };
            d.label(
                Rect(23, 619 + extra, 802, 58),
                error,
                25,
                false,
                d.error,
                CENTER,
            );
            d.button(
                self,
                Cancel,
                Rect(297, 721 + extra, 184, 74),
                "Cancel",
                false,
                "",
            );
            d.button(
                self,
                Confirm,
                Rect(505, 721 + extra, 318, 74),
                "PhoneConfirm",
                true,
                "",
            );
            return;
        }
        let (x, side, clock_x, clock_y, tx, ty) = if installer {
            (261, 326, 282, 595, 337, 588)
        } else {
            (56, 288, 76, 579, 140, 573)
        };
        let mut countdown = self.text("Loading").to_owned();
        if let Some(qr) = &self.phone.qr
            && qr.remaining() > 0
        {
            qr_image(c, d.r(Rect(x, 261, side, side)), qr);
            let seconds = qr.remaining();
            countdown = self
                .text("PhoneExpires")
                .replace("{0}", &format!("{}:{:02}", seconds / 60, seconds % 60));
        } else if self.phone.job != Job::Invite {
            countdown = self.text("PhoneQrExpired").into();
            d.button(
                self,
                Renew,
                Rect(x, 363, side, 74),
                "PhoneRefreshQr",
                false,
                "",
            );
        }
        d.icon("Clock", clock_x, clock_y, 41, d.muted);
        d.label(Rect(tx, ty, 245, 53), &countdown, 28, false, d.muted, LEFT);
        if installer {
            d.label(
                Rect(25, 143, 798, 62),
                self.text("PhoneInstallerTitle"),
                39,
                true,
                d.text,
                CENTER,
            );
            d.label(
                Rect(26, 201, 796, 50),
                self.text("PhoneInstallerHint"),
                29,
                false,
                d.text,
                CENTER,
            );
            d.label(Rect(22, 634, 804, 48), error, 25, false, d.error, CENTER);
            d.label(
                Rect(30, 714, 349, 87),
                self.text("PhoneDownloadOnly"),
                28,
                false,
                d.muted,
                WRAP,
            );
            d.button(self, Back, Rect(396, 721, 146, 74), "PhoneBack", false, "");
            let key = if self.phone.copied {
                "PhoneCopied"
            } else {
                "PhoneCopyLink"
            };
            d.button(self, Copy, Rect(563, 721, 258, 74), key, true, "");
        } else {
            d.label(
                Rect(44, 161, 331, 68),
                self.text("PhoneScan"),
                40,
                true,
                d.text,
                LEFT,
            );
            d.label(
                Rect(434, 161, 387, 68),
                self.text("PhoneEnter"),
                40,
                true,
                d.text,
                LEFT,
            );
            d.label(
                Rect(437, 239, 378, 97),
                self.text("PhoneEnterHint"),
                30,
                false,
                d.muted,
                WRAP,
            );
            d.code(self);
            d.button(
                self,
                Claim,
                Rect(437, 493, 373, 74),
                "Continue",
                true,
                "Arrow",
            );
            d.label(Rect(437, 570, 373, 102), error, 25, false, d.error, WRAP);
            d.icon("Download", 41, 731, 48, d.text);
            d.label(
                Rect(111, 720, 367, 74),
                self.text("PhoneNeedApp"),
                32,
                false,
                d.text,
                LEFT,
            );
            d.button(
                self,
                Share,
                Rect(495, 721, 326, 74),
                "PhoneShareInstaller",
                false,
                "Share",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn phone_code_is_limited_and_claiming_cannot_imply_confirmation() {
        let mut digits = Digits::default();
        digits.replace("123456");
        digits.replace("7");
        assert_eq!(digits.shown_before(6), "123 456");
        digits.select_all();
        digits.replace("12AB34");
        assert_eq!(digits.text, "123456");
        digits.replace("654321");
        assert_eq!(digits.text, "654321");
        digits.select(3, false);
        digits.erase(true);
        assert_eq!(digits.text, "65321");
        let mut modal = Phone::default();
        let rev = modal.start(Job::Claim);
        assert!(!modal.ready(Confirm) && !modal.ready(Controller));
        modal.dismiss();
        assert_ne!(modal.revision, rev);
    }
}
