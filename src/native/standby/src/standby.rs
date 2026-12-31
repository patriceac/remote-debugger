use crate::{
    Change, Install,
    broker::{Broker, Pending, Status},
    mailbox,
};
use rd_receiver::{Event, Presence, StartError};
use std::{
    collections::VecDeque,
    fs,
    io::{self, Write},
    ptr::{null, null_mut},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::System::{Registry::*, RemoteDesktop::WTSGetActiveConsoleSessionId},
    w,
};

const LIMIT: usize = 12;
const REQUEST_TTL: Duration = Duration::from_secs(12);

#[derive(Default)]
struct Queue(VecDeque<(Instant, Pending)>);

impl Queue {
    fn push(&mut self, now: Instant, event: Pending) {
        if self.0.len() < LIMIT {
            self.0.push_back((now + REQUEST_TTL, event));
        }
    }
    fn expire(&mut self, now: Instant) {
        while self.0.front().is_some_and(|(until, _)| *until <= now) {
            self.0.pop_front();
        }
    }
}

fn presence_data(session: u32, relay_connected: bool) -> String {
    serde_json::json!({"pid":std::process::id(), "sessionId":session,
        "ready":true, "relayConnected":relay_connected})
    .to_string()
}

// Presentation only. The broker independently checks the registered user.
// The volatile subkey inherits the machine key's read-only user ACL.
fn show_presence(paths: &Install, live: Option<&Presence>, relay_connected: bool) {
    let session = live
        .filter(|p| p.is_running())
        .and_then(|_| mailbox::registered_session(&paths.sid));
    unsafe {
        let mut key = null_mut();
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\RemoteDebugger\\Standby"),
            0,
            null(),
            REG_OPTION_VOLATILE,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            null(),
            &mut key,
            null_mut(),
        ) != 0
        {
            return;
        }
        let written = session
            .filter(|id| *id == WTSGetActiveConsoleSessionId())
            .is_some_and(|id| {
                let data = presence_data(id, relay_connected);
                RegSetValueExW(
                    key,
                    w!("Presence"),
                    0,
                    REG_BINARY,
                    data.as_ptr(),
                    data.len() as u32,
                ) == 0
            });
        if !written {
            RegDeleteValueW(key, w!("Presence"));
        }
        RegCloseKey(key);
    }
}

// Report only coarse readiness to the installer and the local diagnostics CLI.
// Neither keys, Windows account details nor remote addresses belong in this file.
fn report(paths: &Install, state: &str, connected: bool) -> io::Result<()> {
    let path = paths.state.join("standby.json");
    let temp = paths
        .state
        .join(format!("standby.{}.new", std::process::id()));
    let mut file = fs::File::create_new(&temp)?;
    write!(
        file,
        "{}",
        serde_json::json!({"pid": std::process::id(), "version":env!("CARGO_PKG_VERSION"),"state":state,"relayConnected":connected})
    )?;
    drop(file);
    if let Err(e) = fs::rename(&temp, path) {
        let _ = fs::remove_file(temp);
        return Err(e);
    }
    Ok(())
}

pub fn serve(paths: &Install, changes: Receiver<Change>) -> io::Result<()> {
    show_presence(paths, None, false);
    let broker = Broker::open().map_err(io::Error::other)?;
    let root = paths.state.join("Unattended");
    let mut live: Option<Presence> = None;
    let mut connection = Status::default();
    let mut queue = Queue::default();
    let mut events = mpsc::sync_channel(LIMIT).1;
    let mut retry = Instant::now();
    let mut contact = retry;
    let mut mail = retry;
    let mut refresh = retry;
    let mut retry_state = "";
    let mut wake = retry;
    loop {
        while let Ok(change) = changes.try_recv() {
            match change {
                Change::Stop => {
                    show_presence(paths, None, false);
                    drop(live);
                    let _ = report(paths, "stopped", false);
                    return Ok(());
                }
                Change::Session => refresh = Instant::now(),
            }
        }
        let now = Instant::now();
        if now >= refresh {
            show_presence(paths, live.as_ref(), connection.connected);
            let _ = mailbox::refresh(paths);
            refresh = now + Duration::from_secs(105);
        }
        if now >= mail {
            if mailbox::needs_broker(paths) || paths.state.join("power-operation.json").is_file() {
                broker.wake();
            }
            mail = now + Duration::from_secs(4);
        }
        if live.is_none() && now >= retry {
            let (send, recv) = mpsc::sync_channel(LIMIT);
            match Presence::start(&root, &paths.sid, send) {
                Ok(presence) => {
                    connection = Status {
                        fingerprint: presence.fingerprint().to_owned(),
                        support_id: presence.support_id().to_owned(),
                        ..Default::default()
                    };
                    events = recv;
                    live = Some(presence);
                    retry_state = "";
                }
                Err(error) => {
                    let state = match error {
                        StartError::Disabled | StartError::Missing => "disabled",
                        StartError::Revoked => "revoked",
                        StartError::Unsupported => "unsupported",
                        StartError::Invalid => "invalid",
                        StartError::Io(_) => "unavailable",
                    };
                    if state != retry_state {
                        // Only the existing protected broker may migrate a legacy profile.
                        if state == "unsupported" {
                            broker.wake();
                        }
                        let _ = report(paths, state, false);
                        retry_state = state;
                    }
                    retry = now + Duration::from_secs(2);
                }
            }
        }
        if live.as_ref().is_some_and(|p| !p.is_running()) {
            show_presence(paths, None, false);
            live = None;
            events = mpsc::sync_channel(LIMIT).1;
            queue.0.clear();
            retry = now + Duration::from_millis(500);
            let _ = report(paths, "reloading", false);
            continue;
        }
        queue.expire(now);
        let busy = !queue.0.is_empty();
        if busy && now >= wake {
            broker.wake();
            wake = now + Duration::from_secs(1);
        }
        if live.is_some() && (busy || now >= contact) {
            let delivered = broker.deliver(&connection, queue.0.front().map(|(_, event)| event));
            if delivered.is_ok_and(|v| v) && busy {
                queue.0.pop_front();
                continue;
            }
            contact = now + Duration::from_secs(1);
        }
        // A stopped or changed enrollment invalidates the whole generation,
        // including connections still waiting for the network worker.
        if live.is_none() {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        let timeout = if busy {
            Duration::from_millis(35)
        } else {
            Duration::from_millis(250)
        };
        match events.recv_timeout(timeout) {
            Ok(Event::Ready) => {
                show_presence(paths, live.as_ref(), connection.connected);
                let _ = report(paths, "ready", connection.connected);
            }
            Ok(Event::RelayConnected {
                connected,
                public_ip,
            }) => {
                connection.connected = connected;
                connection.public_ip = public_ip;
                show_presence(paths, live.as_ref(), connected);
                let _ = report(paths, "ready", connected);
                contact = Instant::now();
            }
            Ok(Event::Incoming(socket)) => queue.push(Instant::now(), Pending::Tcp(socket)),
            Ok(Event::Open {
                channel,
                controller_ip,
            }) => queue.push(
                Instant::now(),
                Pending::Relay {
                    channel,
                    controller_ip,
                },
            ),
            Err(mpsc::RecvTimeoutError::Timeout)
                if live.as_ref().is_some_and(Presence::is_running) => {}
            _ => {
                show_presence(paths, None, false);
                live = None;
                events = mpsc::sync_channel(LIMIT).1;
                queue.0.clear();
                retry = Instant::now() + Duration::from_millis(500);
                let _ = report(paths, "reloading", false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_contains_only_session_and_readiness() {
        let value: serde_json::Value = serde_json::from_str(&presence_data(17, false)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"pid":std::process::id(), "sessionId":17,
            "ready":true, "relayConnected":false})
        );
    }

    #[test]
    fn cold_start_queue_has_a_hard_limit_and_a_deadline() {
        let mut q = Queue::default();
        let now = Instant::now();
        for n in 0..LIMIT + 5 {
            q.push(
                now,
                Pending::Relay {
                    channel: format!("{n:032x}"),
                    controller_ip: String::new(),
                },
            );
        }
        assert_eq!(q.0.len(), LIMIT);
        q.expire(now + REQUEST_TTL);
        assert!(q.0.is_empty());
    }
}
