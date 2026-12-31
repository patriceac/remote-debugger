//! Relay agent control state. The signed WebSocket, invitation and stream
//! callback stay in the Windows host. A standby delivery is already registered.
use crate::network::rd_network_relay_retry;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::IpAddr;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    disabled: bool,
    stopped: bool,
    automatic: bool,
    trial: bool,
    registered: Option<i64>,
    channels: u8,
    failures: i32,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(super) enum Event {
    Wan {
        value: bool,
    },
    Enabled {
        value: bool,
    },
    Stop,
    Begin {
        pending: bool,
    },
    Attach {
        wan: bool,
    },
    Pulse {
        pending: bool,
    },
    Message {
        text: String,
    },
    Closed {
        jitter: f64,
    },
    Standby {
        connected: bool,
        ip: String,
        channel: Option<String>,
        controller: Option<String>,
    },
    Release,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Notice {
    Registered {
        public_ip: Option<String>,
    },
    Open {
        channel: String,
        controller_ip: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

fn address(ip: Option<String>) -> String {
    ip.filter(|v| v.parse::<IpAddr>().is_ok())
        .unwrap_or_default()
}

impl State {
    fn open(&mut self, channel: String, controller: Option<String>) -> Value {
        if self.registered.is_none()
            || self.channels >= 12
            || channel.len() != 32
            || !channel.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return json!({});
        }
        self.channels += 1;
        json!({"channel":channel, "controller":address(controller)})
    }

    fn message(&mut self, now: i64, text: &str) -> Value {
        match text {
            "pong" => json!({}),
            "trial-committed" => {
                self.trial = false;
                json!({})
            }
            _ => match serde_json::from_str(text) {
                Ok(Notice::Registered { public_ip }) => {
                    self.registered = Some(now);
                    json!({"ip":address(public_ip)})
                }
                Ok(Notice::Open {
                    channel,
                    controller_ip,
                }) => self.open(channel, controller_ip),
                Ok(Notice::Unknown) => json!({}),
                Err(_) => json!({"invalid":true}),
            },
        }
    }

    pub(super) fn step(&mut self, now: i64, event: Event) -> Value {
        let active = !self.disabled && !self.stopped;
        let mut reply = match event {
            Event::Wan { value } => {
                let changed = self.automatic != value;
                self.automatic = value;
                json!({"abort":changed})
            }
            Event::Enabled { value } => {
                self.disabled = !value;
                if !value {
                    self.registered = None;
                }
                json!({"abort":!value})
            }
            Event::Stop => {
                self.stopped = true;
                self.registered = None;
                json!({"abort":true})
            }
            Event::Begin { pending } if active => {
                self.trial = pending;
                self.registered = None;
                json!({"path":if pending {"trial-agent"} else {"agent"}, "wan":self.automatic,
                    "connect":20000, "pulse":20000, "idle":50000})
            }
            Event::Begin { .. } => json!({"delay":500}),
            // The profile may have changed while Windows signed the request.
            Event::Attach { wan } => json!({"attach":active && wan == self.automatic}),
            Event::Pulse { pending } if active => {
                if self.trial && !pending {
                    // Repeat until acknowledged by the relay.
                    json!({"send":["ping","commit-trial"]})
                } else {
                    json!({"send":["ping"]})
                }
            }
            Event::Message { text } if active => self.message(now, &text),
            Event::Standby {
                connected,
                ip,
                channel,
                controller,
            } if active => {
                self.registered = connected.then_some(now);
                let mut reply = match channel {
                    Some(channel) => self.open(channel, controller),
                    None => json!({}),
                };
                reply["ip"] = json!(address(Some(ip)));
                reply
            }
            Event::Closed { jitter } => {
                if self
                    .registered
                    .take()
                    .is_some_and(|start| now.saturating_sub(start) >= 60_000)
                {
                    self.failures = 0;
                }
                self.failures = (self.failures + 1).min(10);
                json!({"delay":1000. * rd_network_relay_retry(self.failures,jitter)})
            }
            Event::Release => {
                self.channels = self.channels.saturating_sub(1);
                json!({})
            }
            _ => json!({}),
        };
        reply["connected"] = json!(self.registered.is_some());
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn message(text: &str) -> Event {
        Event::Message { text: text.into() }
    }

    #[test]
    fn registration_gates_channels_and_resets_backoff_after_a_minute() {
        let mut state = State::default();
        let open = || {
            message(
                r#"{"type":"open","channel":"0123456789abcdef0123456789abcdef","controllerIp":"invalid"}"#,
            )
        };
        assert!(state.step(0, open())["channel"].is_null());
        for attempt in 1..=2 {
            assert_eq!(
                state.step(0, Event::Closed { jitter: 1. })["delay"],
                attempt as f64 * 1000.
            );
        }
        state.step(1, message(r#"{"type":"registered"}"#));
        for _ in 0..12 {
            assert_eq!(state.step(2, open())["controller"], "");
        }
        assert!(state.step(3, open())["channel"].is_null());
        state.step(4, Event::Release);
        assert!(state.step(5, open())["channel"].is_string());
        assert_eq!(
            state.step(60001, Event::Closed { jitter: 1. })["delay"],
            1000.
        );
        state.step(60002, Event::Enabled { value: false });
        assert_eq!(
            state.step(60003, message(r#"{"type":"registered"}"#))["connected"],
            false
        );
    }

    #[test]
    fn trial_commit_repeats_until_acknowledged() {
        let mut state = State::default();
        assert_eq!(
            state.step(0, Event::Begin { pending: true })["path"],
            "trial-agent"
        );
        let pulse = || Event::Pulse { pending: false };
        for n in 1..=2 {
            assert_eq!(
                state.step(n, pulse())["send"],
                json!(["ping", "commit-trial"])
            );
        }
        state.step(3, message("trial-committed"));
        assert_eq!(state.step(4, pulse())["send"], json!(["ping"]));
    }
}
