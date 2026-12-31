//! A single ordered viewer channel owns the existing user-desktop input
//! ledger. Never accept sign-in, service, scripted or batch operations here.
use super::{DENIED, INVALID, check, displays, input_activity, number};
use crate::input::{self as dispatch, shared};
use serde_json::{Value, json};
use std::{
    io,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::{task::JoinHandle, time::sleep};
use zeroize::Zeroizing;

static CONTACT: Mutex<Option<Instant>> = Mutex::new(None);

pub(in crate::receiver::active) struct InputScope(JoinHandle<()>);

pub(in crate::receiver::active) fn input_scope() -> io::Result<InputScope> {
    let mut contact = CONTACT.lock().map_err(|_| DENIED)?;
    if contact.is_some() || !rd_local_api::trial::active_user() {
        return Err(DENIED.into());
    }
    *contact = Some(Instant::now());
    Ok(InputScope(tokio::spawn(async {
        loop {
            sleep(Duration::from_millis(250)).await;
            let Ok(contact) = CONTACT.lock() else { break };
            let Some(last) = *contact else { break };
            if (dispatch::pending() != 0 || shared::dragging())
                && (last.elapsed() >= Duration::from_secs(3) || !rd_local_api::trial::active_user())
            {
                dispatch::release_user();
            }
        }
    })))
}

impl Drop for InputScope {
    fn drop(&mut self) {
        self.0.abort();
        if let Ok(mut contact) = CONTACT.lock() {
            dispatch::release_user();
            *contact = None;
        }
    }
}

fn validate(args: &Value) -> io::Result<&str> {
    let fields = args.as_object().ok_or(INVALID)?;
    let kind = args["kind"].as_str().ok_or(INVALID)?;
    let valid: &[&str] = match kind {
        "release" | "keepAlive" => &[],
        "text" => &["text"],
        "keyDown" | "keyUp" => &["virtualKey", "extended"],
        "pointer" | "pointerLeave" => &["layoutId", "pointerName"],
        "move" | "down" | "up" | "wheel" | "click" => &[
            "layoutId",
            "x",
            "y",
            "button",
            "delta",
            "sharedPointer",
            "pointerName",
        ],
        _ => return Err(INVALID.into()),
    };
    if fields
        .keys()
        .any(|key| key != "kind" && !valid.contains(&key.as_str()))
    {
        return Err(INVALID.into());
    }
    Ok(kind)
}

pub(in crate::receiver::active) fn input(
    args: &Value,
    current: impl Fn() -> bool,
) -> io::Result<Value> {
    let kind = validate(args)?;
    let mut contact = CONTACT.lock().map_err(|_| DENIED)?;
    let last = contact.as_mut().ok_or(DENIED)?;
    check(&current)?;
    let ok = json!({"sent":true,"applied":true});
    let result = match kind {
        "release" => dispatch::release_user(),
        "keepAlive" => true,
        "keyDown" | "keyUp" => {
            let vk = number(args, "virtualKey", -1)?;
            let extended = match args.get("extended") {
                None => -1,
                Some(v) => i32::from(v.as_bool().ok_or(INVALID)?),
            };
            dispatch::send_key(vk, 0, extended, i32::from(kind == "keyUp")) == 1
        }
        "text" => {
            let text = args["text"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 16 && !s.chars().any(char::is_control))
                .ok_or(INVALID)?;
            let units = Zeroizing::new(text.encode_utf16().collect::<Vec<_>>());
            if units.len() > 4 {
                return Err(INVALID.into());
            }
            dispatch::send_text(&units)
        }
        _ => {
            let code = match kind {
                "move" => 0,
                "down" => 1,
                "up" => 2,
                "click" => 3,
                "wheel" => 4,
                "pointer" => 5,
                "pointerLeave" => 6,
                _ => return Err(INVALID.into()),
            };
            let button = match args.get("button").map(|v| v.as_str()) {
                None | Some(Some("left")) => 1,
                Some(Some("right")) => 2,
                Some(Some("middle")) => 3,
                _ => return Err(INVALID.into()),
            };
            let delta = number(args, "delta", 0)?;
            if (code == 4) != (delta != 0) || !(-1200..=1200).contains(&delta) {
                return Err(INVALID.into());
            }
            let point = [number(args, "x", i32::MIN)?, number(args, "y", i32::MIN)?];
            let layout = args["layoutId"].as_str().ok_or(INVALID)?;
            if !displays::matches(layout, (code < 5).then_some(point)) {
                dispatch::release_user();
                return Err(INVALID.into());
            }
            check(&current)?;
            if code >= 5 || args["sharedPointer"] == true {
                let name = args["pointerName"].as_str().unwrap_or_default();
                if name.len() > 512 {
                    return Err(INVALID.into());
                }
                let reply = shared::apply(code, button, delta, point, name)?;
                if code < 5 {
                    *last = Instant::now();
                    input_activity();
                }
                return Ok(reply);
            }
            dispatch::rd_input_send_pointer(code, button, delta, point[0], point[1]) == 1
        }
    };
    if !result {
        return Err(DENIED.into());
    }
    *last = Instant::now();
    if kind != "keepAlive" {
        input_activity();
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_interactive_viewer_events_are_accepted() {
        for value in [
            json!({"kind":"keyDown","virtualKey":65,"viewerLogon":true}),
            json!({"kind":"text","focusedPasswordField":"field","text":"a"}),
            json!({"kind":"secureAttention"}),
            json!({"kind":"batch","events":[]}),
            json!({"kind":"submitRestartSignIn"}),
            json!({"kind":"chord"}),
        ] {
            assert!(validate(&value).is_err());
        }
        assert!(validate(&json!({"kind":"pointerLeave","layoutId":"A"})).is_ok());
    }
}
