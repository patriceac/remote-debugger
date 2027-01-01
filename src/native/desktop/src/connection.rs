use crate::{draw::*, model::*};
use rd_controller::Peer;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

impl From<&Peer> for Device {
    fn from(p: &Peer) -> Self {
        let android = p.platform == "android";
        let name = if android {
            p.name
                .strip_suffix(" (Android)")
                .filter(|s| !s.is_empty())
                .unwrap_or(&p.name)
        } else {
            &p.name
        };
        let state = rd_update_ui::list_key(p, false);
        Self {
            name: name.to_string(),
            reported_name: p.name.clone(),
            // The desktop and receiver can ship different images in one release.
            fleet_state: if p.state == "conflict" && state == "ConnectionOnline" {
                state
            } else {
                rd_update_ui::state_key(&p.state)
            },
            fingerprint: p.fingerprint.clone(),
            android,
            version: p.version.clone(),
            online: p.online,
            sign_in_ready: p.sign_in_ready,
            state,
            route: p.route.clone(),
            last_seen: p.last_seen_utc.clone(),
            last_connection: p.last_connection_utc.clone(),
            message: p.detail.clone(),
        }
    }
}
impl View {
    pub(crate) fn device_hint(&self, device: &Device) -> String {
        let mut tip = format!(
            "{} · {}",
            device.reported_name,
            self.text(device.fleet_state)
        );
        if !device.version.is_empty() {
            tip.push_str(" · ");
            tip.push_str(&device.version);
        }
        tip
    }

    pub(crate) fn history_time(&self, value: &str, relative: bool) -> String {
        let Ok(at) = OffsetDateTime::parse(value, &Rfc3339) else {
            return "—".into();
        };
        let now = OffsetDateTime::now_utc();
        let delta = now - at;
        if relative {
            if delta.whole_minutes() < 1 {
                return self.text("ConnectionJustNow").into();
            }
            if delta.whole_hours() < 1 {
                return self
                    .text("ConnectionMinutesAgo")
                    .replace("{0}", &delta.whole_minutes().to_string());
            }
            if delta.whole_days() < 1 {
                return self
                    .text("ConnectionHoursAgo")
                    .replace("{0}", &delta.whole_hours().to_string());
            }
        }
        let offset = UtcOffset::local_offset_at(at).unwrap_or(UtcOffset::UTC);
        let local = at.to_offset(offset);
        let day = now.to_offset(offset).date() - local.date();
        let hhmm = format!("{:02}:{:02}", local.hour(), local.minute());
        match day.whole_days() {
            0 => hhmm,
            1 => self.text("ConnectionYesterday").replace("{0}", &hhmm),
            _ => format!(
                "{:02}/{:02}/{} {}",
                local.day(),
                local.month() as u8,
                local.year(),
                hhmm
            ),
        }
    }

    pub fn connection(&mut self, c: &Canvas, w: i32, h: i32) {
        let p = c.colors;
        let x = 240;
        let divider = x + (w - 218 - 44 - 1) * 622 / 1000;
        let width = divider - 23 - x;
        c.fill(Rect(divider, 118, 1, h - 186), p.border);
        let mut y = 125;
        let title = self.text("ConnectionComputers");
        let caption_width = c.measure(title, 28, true, 0).0;
        let add_width = 124.max(c.measure(self.text("PhoneAdd"), 16, false, 0).0 + 68);
        let refresh_width = 114.max(c.measure(self.text("Refresh"), 16, false, 0).0 + 68);
        let update_width =
            130.max(c.measure(self.text("ConnectionUpdateAll"), 16, false, 0).0 + 68);
        let narrow = width < caption_width + add_width + refresh_width + update_width + 90;
        let controls_y = y + if narrow { 52 } else { 0 };
        let refresh_x = x + width - refresh_width - update_width - 12;
        let add_x = if narrow {
            x + width - add_width
        } else {
            refresh_x - add_width - 12
        };
        c.text(Rect(x, y, caption_width, 44), title, 28, true, p.text, LEFT);
        c.text(
            Rect(x + caption_width + 12, y, 67, 44),
            &self.roster.devices.len().to_string(),
            28,
            true,
            p.muted,
            LEFT,
        );
        if !self.lan_only {
            self.button(
                c,
                Rect(add_x, y, add_width, 42),
                Action::AddPhone,
                "PhoneAdd",
                "AddPhone",
                false,
                !self.status.connecting && !self.status.connected,
            );
        }
        let refresh_at = if narrow { x } else { refresh_x };
        self.button(
            c,
            Rect(refresh_at, controls_y, refresh_width, 42),
            Action::Refresh,
            "Refresh",
            "Refresh",
            false,
            !self.status.refreshing && !self.status.connecting,
        );
        self.button(
            c,
            Rect(
                refresh_at + refresh_width + 12,
                controls_y,
                update_width,
                42,
            ),
            Action::UpdateAll,
            "ConnectionUpdateAll",
            "Update",
            false,
            self.can_control
                && !self.status.refreshing
                && !self.status.connecting
                && !self.status.connected
                && self.updates.can_update_all(),
        );
        y = controls_y + 57;
        let max_height = (h - 48 - 20 - 82 - y).max(49);
        let capacity = (max_height / 49).max(1) as usize;
        let n = self.roster.devices.len();
        if self.roster.visible != capacity {
            self.roster.visible = capacity;
            self.roster.reveal();
        }
        let list_width = width - if n > capacity { 17 } else { 0 };
        let compact = list_width < 640;
        let name_width = list_width * if compact { 57 } else { 45 } / 100;
        let version_width = if compact { 0 } else { list_width * 225 / 1000 };
        let status_width = list_width - name_width - version_width;
        let status_x = x + name_width;
        let version_x = status_x + status_width;
        c.fill(
            Rect(x, y, width, 38),
            if p.dark { p.input } else { 0xebf2f6 },
        );
        for (start, span, caption, inset) in [
            (x, name_width, "ConnectionComputer", 34),
            (status_x, status_width, "State", 24),
            (version_x, version_width, "DeviceVersion", 24),
        ] {
            if span <= 0 {
                continue;
            }
            let pad = if compact { 14 } else { inset };
            c.fill(Rect(start, y, 1, 38), p.border);
            c.text(
                Rect(start + pad, y + 1, span - pad, 38),
                &self.text(caption).to_uppercase(),
                19,
                false,
                p.muted,
                LEFT,
            );
        }
        y += 38;
        self.list_area = Rect(x, y, width, 49 * capacity.min(n) as i32);
        let (pad, step, icon, px) = if compact {
            (14, 38, 28, 19)
        } else {
            (33, 54, 32, 21)
        };
        let margin = if compact { 14 } else { 22 };
        self.devices.hints.clear();
        for (i, d) in self
            .roster
            .devices
            .iter()
            .enumerate()
            .skip(self.roster.first)
            .take(capacity)
        {
            let selected = i == self.roster.selected;
            let row = Rect(x, y, list_width, 49);
            self.devices.hints.push((row, wide(&self.device_hint(d))));
            if self.status.can_choose_device() {
                self.areas.push((row, Action::Row(i)));
            }
            let highlight = selected || self.updating(d);
            c.fill(
                row,
                if highlight {
                    if p.dark { p.selected } else { 0xe3f6f8 }
                } else {
                    p.surface
                },
            );
            c.fill(Rect(x, y + 48, list_width, 1), p.border);
            if highlight {
                c.fill(Rect(x, y, 4, 49), TEAL);
            }
            c.glyph(
                Rect(x + pad, y, icon, 49),
                if d.android { "Phone" } else { "Computer" },
                p.text,
            );
            c.text(
                Rect(x + pad + step, y, name_width - 2 * pad - step, 49),
                &d.name,
                px,
                true,
                p.text,
                LEFT,
            );
            self.draw_update_status(
                c,
                d,
                Rect(status_x + margin, y, status_width - 2 * margin, 49),
                px,
            );
            if !compact {
                self.draw_update_version(c, d, Rect(version_x + 22, y, version_width - 44, 49), px);
            }
            y += 49;
        }
        if n > 0 {
            c.fill(Rect(x, y, list_width, 1), p.surface);
        }
        c.text(
            Rect(x, y + 11, width, 28),
            &self.update_summary(),
            17,
            false,
            p.muted,
            LEFT,
        );
        if self.status.refreshing || !self.status.message.is_empty() {
            c.text(
                Rect(x + 4, h - 93, width - 8, 28),
                if !self.status.message.is_empty() {
                    &self.status.message
                } else {
                    self.text("SearchingPcs")
                },
                15,
                false,
                p.muted,
                LEFT,
            );
        }
        let rx = divider + 31;
        let pane = Rect(rx, 118, w - rx - 22, h - 186);
        let saved = c.clip(pane);
        self.draw_pane(
            pane,
            || c.fill(pane, p.canvas),
            |v| v.details(c, rx, w - 22 - rx, h),
        );
        c.unclip(saved);
    }
    fn details(&mut self, c: &Canvas, x: i32, width: i32, h: i32) {
        let p = c.colors;
        let top = 118 - self.right_scroll;
        let d = self.roster.current().cloned();
        let selected = d.is_some();
        let d = d.unwrap_or_default();
        let color = if d.online { TEAL } else { p.muted };
        let (offset, icon) = if width < 365 { (53, 44) } else { (98, 76) };
        c.glyph(
            Rect(x, top + 6, icon, icon),
            if d.android { "Phone" } else { "Computer" },
            p.text,
        );
        c.text(
            Rect(x + offset, top + 4, width - offset - 46, 20),
            self.text("ConnectionSelectedComputer"),
            15,
            false,
            p.muted,
            LEFT,
        );
        let caption = if selected {
            &d.name
        } else {
            self.text("SelectComputer")
        };
        let name_w = (width - offset - 46).max(80);
        // Measure the actual line before adding height. Segoe UI 20pt can
        // round to 37px even though the single-line slot is 36px. Win32's
        // DT_WORDBREAK alone can clip the end of a no-space Windows name.
        let (single, line) = c.measure(caption, 27, true, 0);
        let mut name_h = 36;
        if single <= name_w {
            c.text(
                Rect(x + offset, top + 24, name_w, 36),
                caption,
                27,
                true,
                p.text,
                LEFT,
            );
        } else {
            let wrapped = wrap_caption(caption, name_w, |part| c.measure(part, 27, true, 0).0);
            name_h += line * (wrapped.lines().count().saturating_sub(1) as i32);
            c.text(
                Rect(x + offset, top + 24, name_w, name_h + 2),
                &wrapped,
                27,
                true,
                p.text,
                WRAP,
            );
        }
        let title_top = top;
        let top = top + name_h - 36;
        if selected && self.draw_update_details(c, &d, x, top, width, h) {
            return;
        }
        if selected {
            c.dot(Rect(x + offset, top + 68, 13, 13), color);
            c.text(
                Rect(x + offset + 24, top + 64, width - offset - 24, 24),
                self.text(if self.is_connected_device(&d) {
                    if self.status.reconnecting {
                        "Reconnecting"
                    } else {
                        "Connected"
                    }
                } else if d.online && d.state == "DeviceInUse" {
                    "DeviceInUse"
                } else if d.online {
                    "ConnectionOnline"
                } else {
                    "ConnectionOffline"
                }),
                16,
                false,
                p.muted,
                LEFT,
            );
            if !self.lan_only {
                self.button(
                    c,
                    Rect(x + width - 46, title_top + 11, 46, 36),
                    Action::DeviceMenu,
                    "",
                    "More",
                    false,
                    !self.status.connecting,
                );
            }
        }
        c.fill(Rect(x, top + 105, width, 1), p.border);
        let heading = self.text(if self.status.connecting {
            "ConnectionOpensWhenReady"
        } else if self.lan_only {
            "ChoosePcAndCode"
        } else if selected && !d.online {
            if d.android {
                "ConnectionSharePhone"
            } else {
                "ConnectionCheckSupport"
            }
        } else if d.sign_in_ready && !d.android {
            "ConnectionSignInReady"
        } else {
            "ConnectionInstructions"
        });
        let mut y = top + 118;
        let height = c.measure(heading, 17, false, width).1.max(26);
        c.text(
            Rect(x, y + 2, width, height),
            heading,
            17,
            false,
            p.text,
            WRAP,
        );
        y += height + 15;
        let caption = self.connect_caption();
        let retry = caption == "ConnectionRetry";
        let mut button_width =
            206.max(c.measure(self.text(caption), 16, false, 0).0 + if retry { 62 } else { 30 });
        let mut left = x;
        if self.lan_only {
            use crate::devices::Field;
            let enabled = self.status.can_choose_device();
            c.text(
                Rect(x, y, width, 22),
                self.text("LanIpv4Address"),
                16,
                false,
                p.text,
                LEFT,
            );
            self.device_field(c, Rect(x, y + 27, width, 34), Field::Address, enabled);
            y += 73;
            c.text(
                Rect(x, y, width, 22),
                self.text("SixDigitCode"),
                16,
                false,
                p.text,
                LEFT,
            );
            y += 27;
            self.device_field(
                &c.monospace(),
                Rect(x, y, 150.min(width), 41),
                Field::PairCode,
                enabled,
            );
            button_width = c.measure(self.text(caption), 16, false, 0).0 + 34;
            if width >= 162 + button_width {
                left += 162;
            } else {
                y += 48;
            }
        }
        self.button(
            c,
            Rect(left, y, button_width.min(width), 41),
            Action::Connect,
            caption,
            if retry { "Refresh" } else { "" },
            true,
            (selected || self.lan_only) && !self.status.connecting && !self.status.connected,
        );
        y += 69;
        c.fill(Rect(x, y, width, 1), p.border);
        let current = self.status.connected
            && !self.status.reconnecting
            && !self.status.ending
            && !self.status.route.is_empty()
            && self.status.remote_id.eq_ignore_ascii_case(&d.fingerprint);
        let route = match if current {
            self.status.route.as_str()
        } else {
            d.route.as_str()
        } {
            "lan" | "direct" | "Direct LAN" => self.text("ConnectionDirectLan"),
            "relay" | "Relay" => self.text("ConnectionRelay"),
            "wan" | "Direct WAN" => self.text("ConnectionDirectWan"),
            "" => "—",
            v => v,
        };
        y += 22;
        if selected {
            for (key, value) in [
                (
                    "ConnectionLastSeen",
                    if d.online {
                        self.text("ConnectionJustNow").to_owned()
                    } else {
                        self.history_time(&d.last_seen, true)
                    },
                ),
                (
                    "ConnectionLastSuccess",
                    self.history_time(&d.last_connection, false),
                ),
                (
                    if current {
                        "ConnectionCurrentRoute"
                    } else {
                        "ConnectionLastRoute"
                    },
                    route.into(),
                ),
            ] {
                if value == "—" {
                    continue;
                }
                c.text(
                    Rect(x, y, width / 2, 22),
                    self.text(key),
                    16,
                    false,
                    p.text,
                    LEFT,
                );
                c.text(
                    Rect(x + width / 2, y, width - width / 2, 22),
                    &value,
                    16,
                    false,
                    p.text,
                    RIGHT,
                );
                y += 37;
            }
        }
        y += 6;
        if self.lan_only {
            self.body_height = (y + self.right_scroll + 68 - h).max(0);
            return;
        }
        for (a, key, open) in [
            (Action::Errors, "ConnectionRecentErrors", self.errors),
            (Action::Routing, "ConnectionSettings", self.routing),
        ] {
            c.fill(Rect(x, y, width, 1), p.border);
            let area = Rect(x, y + 1, width, 49);
            let fill = match (self.pointer == Some(a), self.pressed == Some(a), p.dark) {
                (true, true, true) => 0x121212,
                (true, true, false) => 0x62b1d0,
                (true, false, true) => 0x262626,
                _ => p.canvas,
            };
            c.round(area, 6., fill, None);
            self.areas.push((area, a));
            c.glyph(
                Rect(x + 5, y + 1, 20, 49),
                if open { "Down" } else { "Right" },
                p.text,
            );
            c.text(
                Rect(x + 40, y + 1, width - 44, 49),
                self.text(key),
                17,
                false,
                p.text,
                LEFT,
            );
            y += 50;
            if open {
                if a == Action::Errors {
                    y = self.draw_recent_errors(c, x + 32, y, width - 40);
                } else {
                    y = self.draw_route_settings(c, x + 32, y, width - 32);
                }
            }
        }
        c.fill(Rect(x, y, width, 1), p.border);
        self.body_height = (y + 1 + self.right_scroll + 68 - h).max(0);
    }
}

/// Wrap a long host label without confusing, for example, PC-YOLANDE with
/// PC-YOLANDE2. Prefer a word boundary or hyphen, then split at a character.
fn wrap_caption(mut name: &str, width: i32, measure: impl Fn(&str) -> i32) -> String {
    let mut out = String::new();
    while !name.is_empty() {
        let mut boundary = 0;
        let mut end = 0;
        for (i, c) in name.char_indices() {
            let next = i + c.len_utf8();
            if i > 0 && measure(&name[..next]) > width {
                break;
            }
            end = next;
            if c == '-' || c.is_whitespace() {
                boundary = next;
            }
        }
        if end < name.len() && boundary > 0 {
            end = boundary
        }
        if !out.is_empty() {
            out.push('\n')
        }
        out.push_str(name[..end].trim_end());
        name = name[end..].trim_start();
    }
    out
}
#[test]
fn split_image_tooltip_agrees_with_the_online_row() {
    let mut peer = Peer {
        platform: "windows".into(),
        online: true,
        state: "conflict".into(),
        version: format!("{}.0", env!("CARGO_PKG_VERSION")),
        ..Peer::default()
    };
    let device = Device::from(&peer);
    assert_eq!(device.state, "ConnectionOnline");
    assert_eq!(device.fleet_state, device.state);
    peer.version = "99.0.0.0".into();
    assert_eq!(Device::from(&peer).fleet_state, "UpdateControllerFirst");
}

#[test]
fn narrow_device_names_preserve_unique_suffixes() {
    assert_eq!(
        wrap_caption("PC-YOLANDE2", 10, |s| s.chars().count() as i32),
        "PC-\nYOLANDE2"
    );
    assert_eq!(
        wrap_caption("Été 💻 45", 4, |s| s.chars().count() as i32),
        "Été\n💻 45"
    );
}
