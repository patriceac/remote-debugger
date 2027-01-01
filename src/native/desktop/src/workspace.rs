use crate::{draw::*, model::*};
use Action::{Advanced, Settings, Take};
use Page::*;
use windows_sys::Win32::Graphics::Gdi::{DT_END_ELLIPSIS, DT_SINGLELINE, DrawFocusRect};

impl View {
    pub fn draw(&mut self, c: &Canvas, w: i32, h: i32) {
        self.areas.clear();
        if !matches!(self.page, Give | Connection) {
            self.pane = ScrollPane::default();
        }
        let p = c.colors;
        self.list_area = Rect::default();
        self.viewer_area = Rect::default();
        self.viewer.client_width = w;
        self.viewer.chart_bounds = Rect::default();
        if self.full && self.page == Screen {
            self.viewer_area = self.split_chat(c, Rect(0, 0, w, h));
            c.fill(self.viewer_area, 0);
            return;
        }
        let header = if matches!(self.page, Connection | Give) {
            100
        } else if self.status.connected {
            if w - 218 < 1040 { 174 } else { 116 }
        } else {
            96
        };
        self.viewer.header = header;
        c.fill(Rect(0, 0, w, h), p.canvas);
        c.fill(Rect(218, 0, w - 218, header), p.surface);
        c.fill(Rect(218, header - 1, w - 218, 1), p.border);
        c.fill(Rect(218, h - 48, w - 218, 48), p.surface);
        c.fill(Rect(218, h - 48, w - 218, 1), p.border);
        self.rail(c, h);
        let (heading, subtitle) = match self.page {
            Give => ("GiveControl", "GiveControlSubtitle"),
            Connection => ("Connection", "ConnectionInstructions"),
            Screen => ("RemoteScreen", ""),
            Files => ("Files", ""),
            Processes => ("Processes", ""),
            Diagnostics => ("Diagnostics", ""),
        };
        let inset = if self.page == Give {
            28
        } else if self.page == Connection {
            22
        } else {
            18
        };
        let hero = matches!(self.page, Give | Connection);
        let outgoing = self.showing_controller_session();
        let incoming = self.page == Give && self.presence.receiving;
        let interrupted = incoming && self.presence.reconnecting;
        let ending = outgoing && self.status.ending;
        if !hero && outgoing {
            self.session_header(c, w, heading)
        } else {
            let max = w - 218 - 2 * inset - if outgoing || incoming { 285 } else { 0 };
            c.text(
                Rect(218 + inset, if hero { 15 } else { 20 }, max, 55),
                self.text(heading),
                if hero { 40 } else { 26 },
                true,
                p.text,
                DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            c.text(
                Rect(218 + inset, if hero { 66 } else { 56 }, max, 30),
                if hero {
                    self.text(subtitle)
                } else {
                    &self.status.remote
                },
                if hero { 23 } else { 15 },
                false,
                p.muted,
                DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if outgoing || incoming {
                let end = if outgoing {
                    Some(Action::End)
                } else {
                    self.presence.incoming.map(Action::EndReceiving)
                };
                self.button(
                    c,
                    Rect(w - inset - 128, 22, 128, 44),
                    end.unwrap_or(Action::End),
                    "EndSupport",
                    "",
                    false,
                    end.is_some() && !ending,
                );
                let pill = Rect(w - inset - 274, 27, 134, 34);
                let (fill, dot, ink) = match (interrupted, p.dark) {
                    (true, false) => (0xfff4de, 0x8b5e12, 0x8b5e12),
                    (true, true) => (p.input, 0xe7bc6a, 0xe7bc6a),
                    (false, _) => (if p.dark { p.input } else { 0xe3f3e9 }, TEAL, p.text),
                };
                c.round(pill, 17., fill, None);
                c.dot(Rect(pill.0 + 12, pill.1 + 12, 9, 9), dot);
                c.text(
                    Rect(pill.0 + 30, pill.1, 100, 34),
                    self.text(if ending {
                        "ConnectionPending"
                    } else if interrupted {
                        "Reconnecting"
                    } else {
                        "Connected"
                    }),
                    13,
                    false,
                    ink,
                    LEFT,
                );
            }
        }
        let body = Rect(218, header, w - 218, h - header - 48);
        let saved = c.clip(body);
        match self.page {
            Give => self.draw_pane(body, || c.fill(body, p.canvas), |v| v.give(c, w, h)),
            Connection => self.connection(c, w, h),
            Screen => self.screen(c, w, h),
            Files => self.draw_files(c, Rect(218, header, w - 218, h - header - 48)),
            Diagnostics | Processes => {
                self.draw_tools(c, Rect(218, header, w - 218, h - header - 48))
            }
        }
        c.unclip(saved);
        if self.page == Screen && self.status.preference_notice.is_none() {
            self.viewer_footer(c, w, h);
        } else {
            c.glyph(
                Rect(246, h - 34, 20, 20),
                "Shield",
                if p.dark { p.muted } else { 0x8794a1 },
            );
            let notice = self.status.preference_notice;
            let right = self.text(if notice.is_some() {
                "CloseToTrayShort"
            } else {
                "CloseToTray"
            });
            let left_width = if notice.is_some() {
                (w - 334 - c.measure(right, 16, false, 0).0).max(0)
            } else {
                (w - 298) / 2
            };
            c.text(
                Rect(282, h - 47, left_width, 48),
                self.text(notice.unwrap_or(if interrupted {
                    "WaitingForController"
                } else if incoming && self.presence.started_utc.is_some() {
                    "SupportActive"
                } else if self.lan_only {
                    "ConnectionDirectLan"
                } else {
                    "ConnectionPrivateNetwork"
                })),
                16,
                false,
                p.muted,
                LEFT,
            );
            c.text(
                Rect(282 + left_width, h - 47, w - 312 - left_width, 48),
                right,
                16,
                false,
                p.muted,
                RIGHT,
            );
        }
        self.draw_bars(c, w, h);
        if self.page == Connection && !self.modal {
            if self.phone_modal() {
                self.draw_phone(c, w, h)
            } else {
                self.draw_devices(c, w, h)
            }
        }
        if !self.modal
            && let Some(focus) = self.focus
            && let Some((b, _)) = self.areas.iter().find(|(_, a)| *a == focus)
            && b.2 > 10
            && b.3 > 10
        {
            unsafe {
                DrawFocusRect(c.dc, &b.inset(5, 5).scaled(c.dpi));
            }
        }
    }

    fn rail(&mut self, c: &Canvas, h: i32) {
        let p = c.colors;
        c.fill(Rect(0, 0, 218, h), p.rail);
        c.glyph(Rect(20, 24, 42, 42), "Computer", 0x00d3e0);
        c.text(Rect(75, 16, 128, 31), "Remote", 21, true, WHITE, LEFT);
        c.text(Rect(75, 46, 128, 31), "Debugger", 21, true, WHITE, LEFT);
        c.fill(Rect(16, 88, 186, 1), p.selected);
        let controller = self.page != Give;
        let (give, take) = if controller {
            (Rect(16, 90, 186, 42), Rect(16, 136, 186, 42))
        } else {
            (Rect(8, 92, 202, 46), Rect(16, 144, 186, 42))
        };
        self.nav(
            c,
            give,
            Action::Page(Give),
            "GiveControl",
            "Give",
            !controller,
            true,
        );
        if self.can_control {
            self.nav(c, take, Take, "TakeControl", "Take", controller, true);
            if controller {
                c.text(
                    Rect(27, 200, 170, 17),
                    self.text("WorkspaceCaption"),
                    13,
                    false,
                    p.dim,
                    LEFT,
                );
                let mut y = 225;
                for (page, key, icon) in [
                    (Connection, "Connection", "Link"),
                    (Screen, "RemoteScreen", "Computer"),
                    (Files, "Files", "Folder"),
                ] {
                    self.nav(
                        c,
                        Rect(8, y, 202, 45),
                        Action::Page(page),
                        key,
                        icon,
                        self.page == page,
                        page == Connection
                            || page == Screen && self.status.connected
                            || page == Files && self.viewer.files_allowed(),
                    );
                    y += 45;
                }
                self.nav(
                    c,
                    Rect(8, y, 202, 45),
                    Advanced,
                    "AdvancedTools",
                    "Layers",
                    false,
                    true,
                );
                c.glyph(
                    Rect(184, y, 20, 45),
                    if self.advanced { "Down" } else { "Right" },
                    p.text,
                );
                if self.advanced {
                    for (page, key) in [(Processes, "Processes"), (Diagnostics, "Diagnostics")] {
                        y += 40;
                        self.nav(
                            c,
                            Rect(8, y + 5, 202, 40),
                            Action::Page(page),
                            key,
                            key,
                            self.page == page,
                            self.viewer.tools,
                        );
                    }
                }
                if self.allow_power
                    && self.status.connected
                    && self.viewer.available.power
                    && !self.viewer.phone
                    && !self.viewer.view_only
                {
                    y += 45;
                    for (restart, key, icon) in [
                        (true, "RestartPcAction", "Restart"),
                        (false, "ShutdownPcAction", "Wake"),
                    ] {
                        if !restart && self.viewer.available.restart_only {
                            continue;
                        }
                        self.nav(
                            c,
                            Rect(8, y, 202, 38),
                            Action::Power(restart),
                            key,
                            icon,
                            false,
                            self.power_available(),
                        );
                        y += 38;
                    }
                }
            }
        }
        let base = h - if h < 760 { 101 } else { 105 };
        self.nav(
            c,
            Rect(16, base - 53, 186, 46),
            Settings,
            "Settings",
            "Settings",
            false,
            true,
        );
        c.fill(
            Rect(27, base, 165, 1),
            if p.dark { p.muted } else { 0x8199a6 },
        );
        c.glyph(
            Rect(27, base + 17, 22, 22),
            "Shield",
            if p.dark { p.text } else { 0xe1eff6 },
        );
        c.text(
            Rect(65, base + 16, 138, 23),
            &self.machine,
            16,
            false,
            p.dim,
            LEFT,
        );
        if self.can_control {
            c.text(
                Rect(65, base + 41, 138, 23),
                self.text("AdminMode"),
                16,
                false,
                p.dim,
                LEFT,
            );
        }
        c.text(
            Rect(65, base + if self.can_control { 66 } else { 41 }, 138, 23),
            &format!("{} {}", self.text("DeviceVersion"), VERSION),
            16,
            false,
            p.dim,
            LEFT,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn nav(
        &mut self,
        c: &Canvas,
        b: Rect,
        action: Action,
        key: &'static str,
        icon: &str,
        selected: bool,
        enabled: bool,
    ) {
        let p = c.colors;
        let hovering = self.pointer == Some(action) && enabled;
        let fg = if !enabled {
            p.dim
        } else if matches!(action, Take | Action::Page(Give)) {
            WHITE
        } else if p.dark {
            p.text
        } else {
            0xe6eff5
        };
        if enabled {
            self.areas.push((b, action))
        } else {
            crate::accessibility::disabled(b, action)
        }
        if selected || hovering {
            let fill = if hovering {
                if p.dark { 0x434343 } else { 0x234556 }
            } else {
                p.selected
            };
            let clip = c.clip(b);
            c.round(
                b,
                6.,
                fill,
                (action == Take && selected).then_some(0x087f83),
            );
            if selected && action != Take {
                Shape::new(c, b.0, b.1, 1., TEAL, 1.).band(
                    6.,
                    b.3 as f32,
                    if p.dark { TEAL } else { 0x08aab2 },
                )
            }
            c.unclip(clip);
        }
        let inset = match action {
            Action::Page(Processes | Diagnostics) => 46,
            _ if b.0 == 8 => 20,
            Settings => 14,
            _ => 12,
        };
        let x = b.0 + inset;
        c.glyph(
            Rect(x, b.1, 32, b.3),
            icon,
            if action == Take && selected {
                if p.dark { TEAL } else { 0x00d3e0 }
            } else {
                fg
            },
        );
        c.text(
            Rect(
                x + 44,
                b.1 + i32::from(b.3 == 42 || action == Settings || action == Action::Page(Give)),
                b.2 - 48 - inset - if action == Advanced { 20 } else { 0 },
                b.3,
            ),
            self.text(key),
            16,
            false,
            fg,
            LEFT,
        );
    }
    #[allow(clippy::too_many_arguments)]
    pub fn button(
        &mut self,
        c: &Canvas,
        b: Rect,
        a: Action,
        key: &'static str,
        icon: &str,
        primary: bool,
        enabled: bool,
    ) {
        let p = c.colors;
        let hover = self.pointer == Some(a) && enabled;
        let pressed = self.pressed == Some(a) && hover;
        if enabled {
            self.areas.push((b, a))
        } else {
            crate::accessibility::disabled(b, a)
        }
        let (bg, fg, outline) = if !enabled {
            (
                if p.dark { p.input } else { 0xeef2f5 },
                p.muted,
                Some(p.border),
            )
        } else if matches!(a, Action::End | Action::EndReceiving(_)) {
            (
                if p.dark { p.input } else { 0xfff0f1 },
                p.danger,
                Some(if p.dark { p.border } else { 0xffcdd3 }),
            )
        } else if primary {
            (
                if pressed {
                    0x005f66
                } else if hover {
                    0x00a5b3
                } else {
                    TEAL
                },
                WHITE,
                None,
            )
        } else {
            (
                match (pressed, hover, p.dark) {
                    (true, _, true) => 0x171717,
                    (true, _, false) => 0x9d9d9d,
                    (_, true, true) => 0x2d2d2d,
                    _ => p.surface,
                },
                p.text,
                Some(p.border),
            )
        };
        let previous = c.clip(b);
        c.round(b, 6., bg, outline);
        c.unclip(previous);
        let label = self.text(key);
        if label.is_empty() {
            c.glyph(b.inset(8, 8), icon, fg);
            return;
        }
        let mut t = b;
        if b.3 == 42 {
            t.1 += 1;
        }
        if !icon.is_empty() {
            c.glyph(Rect(b.0 + 14, b.1, 24, b.3), icon, fg);
            t.0 += 32;
            t.2 -= 32;
        }
        c.text(t, label, 16, false, fg, CENTER);
    }
}

#[test]
fn unsupported_power_controls_leave_the_original_controller_rail_intact() {
    use crate::{accessibility::tests::test_view, charts::tests::raster};
    let _drawing = Drawing::start().unwrap();
    let mut view = test_view();
    view.advanced = true;
    view.status.connected = true;
    view.viewer.available.power = false;
    let actual = raster(218, 680, 96, false, |c| view.rail(c, 680));
    view.allow_power = false;
    let original = raster(218, 680, 96, false, |c| view.rail(c, 680));
    assert!(actual == original);
}
