//! A single viewer proposal. Only the validated command crosses the input
//! channel. The provider cannot supply a layout, desktop, key code or batch.
use super::*;
use std::sync::atomic::AtomicBool;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    kind: String,
    sensitive: bool,
    text: Option<String>,
    x: Option<u32>,
    y: Option<u32>,
    #[serde(default, deserialize_with = "endpoint")]
    end_x: Option<Option<u32>>,
    #[serde(default, deserialize_with = "endpoint")]
    end_y: Option<Option<u32>>,
}
fn endpoint<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<u32>>, D::Error> {
    serde::Deserialize::deserialize(d).map(Some)
}

// Keep screenshot positions separate from mapped, possibly negative Windows coordinates.
pub struct AssistedAction {
    pub approval: &'static str,
    pub sensitive: bool,
    pub text: Option<String>,
    pub start: Option<(u32, u32)>,
    pub end: Option<(u32, u32)>,
    payload: Option<Value>,
    phone: bool,
    layout: Geometry,
}

fn literal(s: &str) -> bool {
    (1..=512).contains(&s.encode_utf16().count()) && !s.chars().any(|c| c.is_control() ||
        matches!(c as u32,0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2 | 0x180e | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f | 0xfeff | 0xfff9..=0xfffb | 0x110bd | 0x110cd | 0x13430..=0x1343f | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a | 0xe0001 | 0xe0020..=0xe007f))
}
fn system_swipe((x, y): (i32, i32), (ex, ey): (i32, i32), g: &Geometry) -> bool {
    let (dx, dy) = (ex - x, ey - y);
    let (w, h) = (g.width, g.height);
    let (edge_x, edge_y) = ((w / 28).max(12), (h / 35).max(12));
    dx == 0 && dy == 0
        || y <= edge_y && dy > h / 11 && dy > dx.abs()
        || y >= h - edge_y && -dy > h / 12 && -dy > dx.abs()
        || dx.abs() > dy.abs() && (x <= edge_x && dx > w / 12 || x >= w - edge_x && -dx > w / 12)
}
impl AssistedAction {
    pub fn parse(json: &str, phone: bool, g: &Geometry, (w, h): (u32, u32)) -> Option<Self> {
        if json.len() > 16384
            || json.encode_utf16().count() > 4096
            || w == 0
            || h == 0
            || g.layout_id.trim().is_empty()
            || !(1..=65536).contains(&g.width)
            || !(1..=65536).contains(&g.height)
            || g.x.checked_add(g.width).is_none()
            || g.y.checked_add(g.height).is_none()
            || phone && (g.x != 0 || g.y != 0)
        {
            return None;
        }
        let a: Arguments = serde_json::from_str(json).ok()?;
        if !phone && (a.end_x.is_some() || a.end_y.is_some()) {
            return None;
        }
        let kind = a.kind.as_str();
        let approval = match (phone, kind) {
            (_, "wait") => "",
            (_, "type") if literal(a.text.as_deref()?) => "ChatAllowType",
            (false, "click") => "ChatAllowClick",
            (false, "double_click") => "ChatAllowDouble",
            (false, "right_click") => "ChatAllowRight",
            (false, "key") => "ChatAllowKey",
            (false, "scroll_up") => "ChatAllowScrollUp",
            (false, "scroll_down") => "ChatAllowScrollDown",
            (true, "tap") => "ChatAllowTap",
            (true, "long_press") => "ChatAllowHold",
            (true, "swipe") => "ChatAllowSwipe",
            (true, "back") => "ChatAllowBack",
            (true, "home") => "ChatAllowHome",
            (true, "overview") => "ChatAllowOverview",
            _ => return None,
        };
        let mut start = None;
        let mut end = None;
        let map = |(x, y): (u32, u32)| {
            (x < w && y < h).then(|| {
                (
                    g.x + (i64::from(x) * i64::from(g.width) / i64::from(w)) as i32,
                    g.y + (i64::from(y) * i64::from(g.height) / i64::from(h)) as i32,
                )
            })
        };
        let payload = match kind {
            "wait" => None,
            "type" => Some(json!({"kind":"text","text":a.text})),
            "key" => {
                let vk = match a.text.as_deref()? {
                    "Enter" => 13,
                    "Tab" => 9,
                    "Escape" => 27,
                    "Backspace" => 8,
                    "ArrowLeft" => 37,
                    "ArrowUp" => 38,
                    "ArrowRight" => 39,
                    "ArrowDown" => 40,
                    _ => return None,
                };
                Some(
                    json!({"kind":"batch","events":[{"kind":"keyDown","virtualKey":vk},{"kind":"keyUp","virtualKey":vk}]}),
                )
            }
            "back" | "home" | "overview" => Some(json!({"kind":"system","action":kind})),
            _ => {
                start = Some((a.x?, a.y?));
                let (x, y) = map(start?)?;
                if phone {
                    let mut points = vec![(x, y)];
                    let duration = match kind {
                        "swipe" => {
                            end = Some((a.end_x??, a.end_y??));
                            let last = map(end?)?;
                            if system_swipe((x, y), last, g) {
                                return None;
                            }
                            points.push(last);
                            320
                        }
                        "long_press" => 600,
                        _ => 60,
                    };
                    Some(
                        json!({"kind":"touch","layoutId":g.layout_id,"strokes":[{"start":0,"duration":duration,"points":points}]}),
                    )
                } else if matches!(kind, "scroll_up" | "scroll_down") {
                    Some(
                        json!({"kind":"wheel","layoutId":g.layout_id,"x":x,"y":y,"delta":if kind=="scroll_up"{360}else{-360}}),
                    )
                } else {
                    let event = |k: &str| json!({"kind":k,"x":x,"y":y,"button":if kind=="right_click"{"right"}else{"left"},"layoutId":g.layout_id});
                    let mut events = vec![event("down"), event("up")];
                    if kind == "double_click" {
                        events.extend_from_within(..);
                    }
                    Some(json!({"kind":"batch","events":events}))
                }
            }
        };
        if !matches!(kind, "type" | "key") && a.text.is_some()
            || start.is_none() && (a.x.is_some() || a.y.is_some())
            || end.is_none() && (a.end_x.flatten().is_some() || a.end_y.flatten().is_some())
        {
            return None;
        }
        let payload = payload.map(|v| {
            if !phone && v["kind"] != "batch" {
                json!({"kind":"batch","events":[v]})
            } else {
                v
            }
        });
        Some(Self {
            approval,
            start,
            end,
            sensitive: a.sensitive,
            text: a.text,
            payload,
            phone,
            layout: g.clone(),
        })
    }
    pub fn wait_only(&self) -> bool {
        self.payload.is_none()
    }
}

impl Session {
    /// An action must be confirmed by this exact live, signed-in receiver.
    /// No blind retries after an ambiguous acknowledgement.
    pub fn send_assisted_action(
        &self,
        target: &InputTarget,
        action: &AssistedAction,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let state = self.state();
        let desktop = state.desktop.borrow().clone();
        if target.is_sign_in()
            || target.layout != action.layout
            || desktop.android != action.phone
            || (!desktop.android && desktop.restricted)
        {
            return Err(denied());
        }
        let payload = action.payload.as_ref().ok_or_else(denied)?;
        let reply = self.submit_payloads(target, &desktop, vec![payload.clone()], Some(cancel))?;
        if reply["applied"] != true {
            return Err(denied());
        }
        Ok(())
    }

    pub fn refresh_assisted_frame(&self, target: &InputTarget) -> io::Result<()> {
        let state = self.state();
        let desktop = state.desktop.borrow().clone();
        if target.is_sign_in() || desktop.android || desktop.restricted {
            return Err(denied());
        }
        state.input_ready(target, &desktop)?;
        self.runtime
            .block_on(state.request_sample(&desktop))
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_approved_actions_map_to_one_receiver_command() {
        let mut g = Geometry {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
            layout_id: "primary".into(),
        };
        let parse = |s: &str| AssistedAction::parse(s, false, &g, (960, 540));
        let click = parse(r#"{"kind":"click","x":400,"y":100,"sensitive":false}"#).unwrap();
        assert_eq!(click.payload.unwrap()["events"][0]["x"], -1120);
        for bad in [
            r#"{"kind":"click","x":960,"y":0,"sensitive":false}"#,
            r#"{"kind":"type","text":"a\u202eb","sensitive":false}"#,
            r#"{"kind":"key","text":"F4","sensitive":true}"#,
            r#"{"kind":"wait","sensitive":false,"sensitive":true}"#,
            r#"{"kind":"wait","sensitive":false,"end_x":null}"#,
        ] {
            assert!(parse(bad).is_none())
        }
        g.x = 0;
        assert!(
            AssistedAction::parse(
                r#"{"kind":"swipe","x":0,"y":20,"end_x":340,"end_y":20,"sensitive":false}"#,
                true,
                &g,
                (960, 540)
            )
            .is_none()
        );
    }
}
