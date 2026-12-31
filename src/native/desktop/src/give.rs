use crate::{draw::*, model::*};
impl View {
    pub fn support_disabled(&self) -> bool {
        self.can_control && !self.presence.support_enabled
    }
    pub fn readiness(&self) -> &'static str {
        if self.presence.receiving {
            "PcBeingAssisted"
        } else if self.presence.pairing_code.is_some() {
            "ShareCode"
        } else if self.support_disabled() {
            "AdminMaintenanceDisabled"
        } else if self.presence.ready {
            "GiveReady"
        } else {
            "AgentUnavailable"
        }
    }
    pub fn sleep_status(&self) -> &'static str {
        if self.status.sleep_suspended {
            "Suspended"
        } else {
            "GiveSleepAllowed"
        }
    }
    pub fn receiving_label(&self) -> Option<String> {
        if !self.presence.receiving {
            return None;
        }
        let duration = match self.presence.receiving_minutes.unwrap_or_default() {
            0 => self.text("JustNow").to_owned(),
            minutes @ 1..=59 => format!("{minutes} min"),
            minutes => format!("{} h {:02}", minutes / 60, minutes % 60),
        };
        Some(self.text("ConnectedDuration").replace("{0}", &duration))
    }
    pub fn maintenance_status(&self) -> &'static str {
        if !self.user_admin {
            "WindowsMaintenanceHelp"
        } else if self.can_control {
            "WindowsMaintenanceAdministrator"
        } else {
            "WindowsMaintenanceShared"
        }
    }
    pub fn give(&mut self, c: &Canvas, w: i32, h: i32) {
        let p = c.colors;
        let width = (w - 218 - 86).max(300);
        let stacked = width < 800;
        let lw = if stacked {
            width
        } else {
            (width - 74) * 545 / 1000
        };
        let rw = if stacked { width } else { width - lw - 74 };
        let x = 265;
        let y = 126 - self.give_scroll;
        {
            let g = Shape::new(c, x, y + 8, 1., p.text, 4.);
            g.rect(7., 14., 84., 52.);
            g.line(49., 66., 49., 82.);
            g.line(30., 82., 68., 82.);
        }
        let label = |dx, dy, width, key, size, bold, col| {
            let text = self.text(key);
            let height = c.measure(text, size, bold, width).1;
            c.text(Rect(dx, dy, width, height), text, size, bold, col, WRAP);
            dy + height
        };
        label(
            x + 127,
            y + 14,
            lw - 127,
            "GiveThisComputer",
            17,
            false,
            p.muted,
        );
        let name_height = c.measure(&self.machine, 38, true, lw - 127).1;
        c.text(
            Rect(x + 127, y + 36, lw - 127, name_height),
            &self.machine,
            38,
            true,
            p.text,
            WRAP,
        );
        let top = y + (70 + name_height).max(134);
        let ready = self.presence.ready && !self.support_disabled();
        let icon_ready = self.presence.receiving || ready;
        c.glyph(
            Rect(x, top, 40, 40),
            if icon_ready { "CheckCircle" } else { "Info" },
            if icon_ready { TEAL } else { p.muted },
        );
        let b = label(x + 62, top - 1, lw - 62, self.readiness(), 26, true, p.text);
        let b = label(
            x + 62,
            b + 4,
            lw - 62,
            if self.presence.receiving {
                "ConnectionStaysVisible"
            } else if self.presence.pairing_code.is_some() {
                "EnterCodeOnController"
            } else if ready {
                "GiveWaiting"
            } else if self.support_disabled() {
                "AdminMaintenanceDisabledMessage"
            } else {
                "NoActiveConnection"
            },
            18,
            false,
            p.muted,
        );
        let rule = (y + 222).max(b + 24);
        c.fill(Rect(x, rule, lw, 1), p.border);
        let note = if let Some(state) = self.receiving_label() {
            // agentState inherits the form's 10.5 pt Segoe UI. When support
            // is active this row replaces both numbered connection steps.
            let top = rule + 26;
            let height = c.measure(&state, 14, false, lw).1;
            c.text(Rect(x, top, lw, height), &state, 14, false, p.text, WRAP);
            top + height + 28
        } else if let Some(code) = &self.presence.pairing_code {
            let top = rule + 26;
            c.text(Rect(x, top, lw, 65), code, 40, true, p.text, LEFT);
            top + 92
        } else if let Some(warning) = &self.presence.warning {
            let top = rule + 26;
            let height = c.measure(warning, 16, false, lw).1;
            c.text(Rect(x, top, lw, height), warning, 16, false, p.text, WRAP);
            top + height + 24
        } else {
            let mut step = label(x, rule + 26, lw, "GiveConnectHeading", 25, true, p.text) + 24;
            for i in [1, 2] {
                c.dot(
                    Rect(x, step, 43, 43),
                    if p.dark { p.input } else { 0xe4eff5 },
                );
                c.text(
                    Rect(x, step, 44, 44),
                    &i.to_string(),
                    22,
                    true,
                    p.text,
                    CENTER,
                );
                let bottom = if i == 1 {
                    label(
                        x + 72,
                        step + 8,
                        lw - 72,
                        "GiveInstructionOne",
                        18,
                        false,
                        p.text,
                    )
                } else {
                    let text = self
                        .text("GiveInstructionTwo")
                        .replace("{0}", &self.machine);
                    let mut start = x + 72;
                    let mut row = step + 8;
                    // The original label lays out words and whitespace separately.
                    // Keep punctuation attached to the emphasized machine name.
                    let mut rest = text.as_str();
                    while let Some(first) = rest.chars().next() {
                        let whitespace = first.is_whitespace();
                        let split = rest
                            .find(|ch: char| ch.is_whitespace() != whitespace)
                            .unwrap_or(rest.len());
                        let (word, tail) = rest.split_at(split);
                        rest = tail;
                        let bold = !self.machine.is_empty() && word.contains(&self.machine);
                        let width = c.measure(word, 18, bold, 0).0;
                        if start > x + 72 && start + width > x + lw {
                            start = x + 72;
                            row += 25;
                        }
                        if start == x + 72 && whitespace {
                            continue;
                        }
                        c.text(
                            Rect(start, row, width + 1, 25),
                            word,
                            18,
                            bold,
                            p.text,
                            LEFT,
                        );
                        start += width;
                    }
                    row + 25
                };
                step = (step + 44).max(bottom) + 16;
            }
            step - 16 + 50
        };
        c.glyph(Rect(x + 4, note, 28, 28), "Shield", p.muted);
        let left_bottom = label(
            x + 54,
            note + 4,
            lw - 54,
            if self.presence.receiving {
                "AuthenticatedControllerNote"
            } else if ready {
                "GiveAuthorizedOnly"
            } else {
                "PcNoLongerAccessible"
            },
            16,
            false,
            p.muted,
        ) + 24;
        let rx = if stacked { x } else { x + lw + 74 };
        let ry = if stacked { left_bottom + 36 } else { y };
        let lx = rx + 77;
        let vx = rx
            + (rw - 118).min(
                (rw * 565 / 1000)
                    .max(77 + c.measure(self.text("AdminMaintenance"), 18, false, 0).0 + 16),
            );
        let span = vx - lx - 12;
        let rule_at = |yy| c.fill(Rect(rx, yy, rw, 1), p.border);
        label(rx, ry + 13, rw, "GivePermissions", 29, true, p.text);
        rule_at(ry + 70);
        c.glyph(Rect(rx + 8, ry + 94, 38, 38), "Globe", p.text);
        let net = label(
            lx,
            ry + 104,
            span,
            if self.can_control {
                "InternetLabel"
            } else {
                "PrivateNetwork"
            },
            18,
            false,
            p.text,
        );
        c.dot(
            Rect(vx, ry + 105, 16, 16),
            if ready && self.presence.relay {
                TEAL
            } else {
                p.muted
            },
        );
        let net = net.max(label(
            vx + 37,
            ry + 104,
            rx + rw - vx - 37,
            if self.support_disabled() {
                "AdminMaintenanceDisabled"
            } else if self.presence.relay {
                "Ready"
            } else {
                "ConnectionOffline"
            },
            18,
            false,
            p.text,
        ));
        let yy = (ry + 156).max(net + 22);
        rule_at(yy);
        c.glyph(Rect(rx + 8, yy + 23, 38, 38), "Moon", p.text);
        let _ = label(lx, yy + 33, span, "Sleep", 18, false, p.text);
        label(
            vx + 5,
            yy + 33,
            rx + rw - vx - 5,
            self.sleep_status(),
            18,
            false,
            p.text,
        );
        let yy = (label(
            lx,
            yy + 70,
            (rw - 77).min(280),
            "GiveSleepHelp",
            16,
            false,
            p.muted,
        ) + 19)
            .max(ry + 289);
        let toggle = Rect(vx, yy + 26, rx + rw - vx, 36);
        let mut yy = yy;
        if self.can_control {
            rule_at(yy);
            c.glyph(Rect(rx + 8, yy + 23, 38, 38), "Shield", p.text);
            let bottom = label(lx, yy + 33, span, "AdminMaintenance", 18, false, p.text);
            yy = label(
                lx,
                (yy + 75).max(bottom + 14),
                rw - 77,
                "GiveMaintenanceHelp",
                16,
                false,
                p.muted,
            );
            if self.presence.support_enabled {
                yy = label(
                    lx + 4,
                    yy + 8,
                    rw - 82,
                    if ready { "Ready" } else { "Preparing" },
                    16,
                    false,
                    if ready { TEAL } else { p.muted },
                );
            }
            yy += 20;
        }
        let mut sharing = None;
        if self.presence.scope.is_some() {
            rule_at(yy);
            c.glyph(Rect(rx + 8, yy + 23, 38, 38), "Shield", p.text);
            yy = label(
                lx,
                yy + 30,
                rw - 77,
                "WindowsMaintenance",
                18,
                false,
                p.text,
            );
            yy = label(
                lx,
                yy + 6,
                (rw - 77).min(390),
                self.maintenance_status(),
                16,
                false,
                p.muted,
            ) + 22;
            rule_at(yy);
            c.glyph(Rect(rx + 8, yy + 20, 38, 38), "Users", p.text);
            let bottom = label(lx, yy + 30, span, "WindowsSharing", 18, false, p.text);
            sharing = Some(Rect(vx, yy + 23, rx + rw - vx, 36));
            yy = label(
                lx,
                (yy + 70).max(bottom + 14),
                (rw - 77).min(360),
                "WindowsSharingHelp",
                16,
                false,
                p.muted,
            );
        }
        let bottom = left_bottom.max(yy + 24).max(y + 520);
        if !stacked {
            c.fill(Rect(x + lw + 34, y, 1, bottom - y), p.border);
        }
        self.body_height = (bottom + self.give_scroll + 28 - (h - 48)).max(0);
        if self.can_control {
            self.toggle(
                c,
                toggle,
                self.presence.support_enabled,
                Action::Support,
                !self.presence.busy,
            );
        }
        if let Some(b) = sharing {
            self.toggle(
                c,
                b,
                self.presence.sharing,
                Action::Sharing,
                !self.presence.busy,
            );
        }
    }
    fn toggle(&mut self, c: &Canvas, b: Rect, on: bool, a: Action, enabled: bool) {
        if enabled {
            self.areas.push((b, a))
        } else {
            crate::accessibility::disabled(b, a)
        }
        let track = Shape::new(c, b.0, b.1, 1., TEAL, 1.);
        track.round(
            [0., 1., 62., 34.],
            17.,
            Some(if enabled && on { TEAL } else { 0xa1abb9 }),
            false,
        );
        track.disc([if on { 32. } else { 4. }, 5., 26., 26.], WHITE);
        drop(track);
        c.text(
            Rect(b.0 + 78, b.1 + 1, b.2 - 78, b.3),
            self.text(if on { "GiveOn" } else { "GiveOff" }),
            18,
            false,
            c.colors.muted,
            LEFT,
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn incoming_control_never_targets_the_other_open_role() {
        use crate::{
            accessibility::tests::test_view,
            charts::tests::raster,
            model::{Action, Page},
        };
        let mut v = test_view();
        v.page = Page::Give;
        v.status.connected = true;
        v.presence.receiving = true;
        v.presence.incoming = Some(Default::default());
        v.presence.receiving_minutes = Some(63);
        assert_eq!(
            v.receiving_label().as_deref(),
            Some("Connecté · assistance depuis 1 h 03")
        );
        raster(1420, 920, 96, false, |c| v.draw(c, 1420, 920));
        assert!(
            v.areas
                .iter()
                .any(|(_, a)| matches!(a, Action::EndReceiving(_)))
        );
        assert!(!v.areas.iter().any(|(_, a)| *a == Action::End));
        v.presence.receiving = false;
        assert!(v.receiving_label().is_none());
        raster(1420, 920, 96, false, |c| v.draw(c, 1420, 920));
        assert!(
            !v.areas
                .iter()
                .any(|(_, a)| matches!(a, Action::End | Action::EndReceiving(_)))
        );
    }

    #[test]
    fn receiving_support_and_sleep_follow_their_own_active_signals() {
        let mut v = crate::accessibility::tests::test_view();
        v.presence.support_enabled = true;
        v.presence.ready = true;
        v.presence.busy = true;
        assert_eq!(v.readiness(), "GiveReady");
        v.presence.receiving = true;
        assert_eq!(v.readiness(), "PcBeingAssisted");
        assert_eq!(v.sleep_status(), "GiveSleepAllowed");
        v.status.sleep_suspended = true;
        assert_eq!(v.sleep_status(), "Suspended");
    }
}
