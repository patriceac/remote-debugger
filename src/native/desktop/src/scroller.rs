//! Mouse, track and keyboard scrolling share the same logical offsets.
use crate::{
    App,
    draw::{Canvas, Rect},
    model::{Page, View},
};
use windows_sys::Win32::{
    Foundation::RECT,
    UI::{
        Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
        WindowsAndMessaging::*,
    },
};

#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Devices,
    Details,
    Permissions,
}
#[derive(Clone, Copy)]
struct Bar {
    pane: Pane,
    track: Rect,
    position: i32,
    limit: i32,
    page: i32,
}
impl Bar {
    fn thumb(self) -> Rect {
        let h = self.track.3;
        let size = (i64::from(h) * i64::from(self.page)
            / i64::from((self.limit + self.page).max(1))) as i32;
        let height = size.max(22).min(h);
        let y = (h - height) * self.position.clamp(0, self.limit) / self.limit.max(1);
        Rect(self.track.0 + 5, self.track.1 + y, 7, height)
    }
    fn offset(self, y: i32, grab: i32) -> i32 {
        let span = (self.track.3 - self.thumb().3).max(1);
        let rel = (y - self.track.1 - grab).clamp(0, span);
        ((i64::from(rel) * i64::from(self.limit) + i64::from(span / 2)) / i64::from(span)) as i32
    }
    fn set(self, v: &mut View, position: i32) {
        let t = position.clamp(0, self.limit);
        match self.pane {
            Pane::Devices => v.roster.first = t as usize,
            Pane::Details => v.right_scroll = t,
            Pane::Permissions => v.give_scroll = t,
        }
    }
}

impl View {
    fn bars(&self, w: i32, h: i32) -> impl Iterator<Item = Bar> {
        let rows = &self.roster;
        let n = rows.devices.len().saturating_sub(rows.visible) as i32;
        let list = self.list_area;
        let devices = Bar {
            pane: Pane::Devices,
            track: Rect(list.0 + list.2 - 17, list.1, 17, list.3),
            position: rows.first as i32,
            limit: n,
            page: rows.visible as i32,
        };
        let (pane, start, end, position) = if self.page == Page::Connection {
            (Pane::Details, 118, 68, self.right_scroll)
        } else {
            (Pane::Permissions, 100, 48, self.give_scroll)
        };
        let body = Bar {
            pane,
            track: Rect(w - 17, start, 17, h - start - end),
            position,
            limit: self.body_height,
            page: h - start - end,
        };
        [devices, body]
            .into_iter()
            .filter(|b| b.limit > 0 && b.track.3 > 0 && b.page > 0)
    }
    pub fn draw_bars(&self, c: &Canvas, w: i32, h: i32) {
        if !matches!(self.page, Page::Give | Page::Connection) {
            return;
        }
        for bar in self.bars(w, h) {
            c.fill(bar.track, c.colors.input);
            c.round(bar.thumb(), 3., c.colors.muted, None);
        }
    }
}

pub struct Drag(Pane, i32);
impl App {
    pub fn scroll_mouse(&mut self, msg: u32, x: i32, y: i32) -> bool {
        if matches!(msg, WM_CANCELMODE | WM_CAPTURECHANGED | WM_KILLFOCUS) {
            self.drag_scroll = None;
            return false;
        }
        let v = &mut self.view;
        if v.modal
            || v.device_modal()
            || v.phone_modal()
            || !matches!(v.page, Page::Give | Page::Connection)
        {
            self.drag_scroll = None;
            return false;
        }
        if self.drag_scroll.is_some() && msg == WM_LBUTTONUP {
            self.drag_scroll = None;
            unsafe {
                ReleaseCapture();
            }
            return true;
        }
        if !matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK)
            && !(msg == WM_MOUSEMOVE && self.drag_scroll.is_some())
        {
            return false;
        }
        let mut b = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut b) } == 0 {
            return false;
        }
        let units = |n: i32| (n * 96 + self.dpi as i32 - 1) / self.dpi as i32;
        let bar = v
            .bars(units(b.right), units(b.bottom))
            .find(|bar| match self.drag_scroll {
                Some(Drag(pane, _)) => bar.pane == pane,
                None => bar.track.contains(x, y),
            });
        let Some(bar) = bar else { return false };
        let thumb = bar.thumb();
        if let Some(Drag(_, grab)) = self.drag_scroll {
            bar.set(v, bar.offset(y, grab));
        } else if y >= thumb.1 && y < thumb.1 + thumb.3 {
            self.drag_scroll = Some(Drag(bar.pane, y - thumb.1));
            unsafe {
                SetCapture(self.hwnd);
            }
        } else {
            bar.set(
                v,
                bar.position + if y < thumb.1 { -bar.page } else { bar.page },
            );
        }
        v.pressed = None;
        self.dirty = true;
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_grabbed_scrollbar_reaches_both_ends() {
        let bar = Bar {
            pane: Pane::Devices,
            track: Rect(88, 20, 17, 294),
            limit: 23,
            position: 23,
            page: 6,
        };
        assert_eq!(bar.thumb().1 + bar.thumb().3, 314);
        assert_eq!(bar.offset(2, 10), 0);
        assert_eq!(bar.offset(314, 10), 23);
    }
}
