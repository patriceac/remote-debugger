use super::{Enrollment, Event, profile::is_hex};
use futures_util::{SinkExt, StreamExt};
use http_body_util::Full;
use hyper::{Request, StatusCode, body::Bytes, client::conn::http1, header::HeaderName};
use hyper_util::rt::TokioIo;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use std::{
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::mpsc::{SyncSender, TrySendError},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{Instant, interval_at, sleep, timeout},
};
use tokio_native_tls::{TlsConnector, TlsStream};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Error, Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Control = WebSocketStream<TlsStream<TcpStream>>;
const PULSE: Duration = Duration::from_secs(20);
const TIMEOUT: Duration = Duration::from_secs(50);
const ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub(super) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    // The buffer is valid for N bytes for the duration of this call.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            N as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    Ok(bytes)
}

pub(super) struct Network {
    tls: TlsConnector,
    trial_marker: PathBuf,
}

// The signed service is installed in Support beside UpdateTrial.Marker.
// An inaccessible marker is not evidence that the update committed.
fn trial_pending(marker: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(marker), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn registration_path(session: &str, trial: bool) -> String {
    let action = if trial { "trial-agent" } else { "agent" };
    format!("/v1/sessions/{session}/{action}")
}

impl Network {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            tls: native_tls::TlsConnector::new()
                .map_err(io::Error::other)?
                .into(),
            trial_marker: std::env::current_exe()?.with_file_name("pending-update.json"),
        })
    }

    async fn tls(&self, profile: &Enrollment) -> Result<TlsStream<TcpStream>> {
        let host = profile.origin.host().ok_or("missing host")?;
        let host = host.trim_matches(['[', ']']);
        let tcp = TcpStream::connect((host, profile.origin.port_u16().unwrap_or(443))).await?;
        Ok(self.tls.connect(host, tcp).await?)
    }

    pub async fn allowed(&self, profile: &Enrollment, body: Vec<u8>) -> bool {
        matches!(
            timeout(Duration::from_secs(4), self.access(profile, body)).await,
            Ok(Ok(true))
        )
    }

    // Only 204 from the configured TLS origin authorizes disclosure. No redirects,
    // cookies, response bodies, or retry with a different device identity.
    async fn access(&self, profile: &Enrollment, body: Vec<u8>) -> Result<bool> {
        let tls = TokioIo::new(self.tls(profile).await?);
        let (mut client, connection) = http1::Builder::new()
            .max_buf_size(8192)
            .handshake(tls)
            .await?;
        let mut request = Request::post("/v1/access")
            .header(
                "Host",
                profile.origin.authority().ok_or("missing host")?.as_str(),
            )
            .header("Cache-Control", "no-store")
            .header("Content-Type", "application/json");
        for (name, value) in profile
            .identity
            .headers("POST", "/v1/access", &body, None)?
        {
            request = request.header(name, value);
        }
        let response = client.send_request(request.body(Full::new(Bytes::from(body)))?);
        tokio::pin!(response);
        let reply = tokio::select! {
            result = &mut response => result?,
            _ = connection => response.await?,
        };
        Ok(reply.status() == StatusCode::NO_CONTENT)
    }

    async fn connect(&self, profile: &Enrollment, trial: bool) -> Result<Option<Control>> {
        let path = registration_path(&profile.session, trial);
        let authority = profile.origin.authority().ok_or("missing host")?;
        let mut request = format!("wss://{authority}{path}").into_client_request()?;
        let tls = self.tls(profile).await?;
        let headers = request.headers_mut();
        for (name, value) in profile
            .identity
            .headers("GET", &path, &[], Some(&profile.key))?
        {
            headers.insert(HeaderName::from_bytes(name.as_bytes())?, value.parse()?);
        }
        let encoded = utf8_percent_encode(&profile.name, ESCAPE).to_string();
        let mut session_key = hyper::header::HeaderValue::from_str(&profile.key)?;
        session_key.set_sensitive(true);
        headers.insert("x-session-key", session_key);
        headers.insert("x-computer-name", encoded.parse()?);
        headers.insert(
            "x-computer-fingerprint",
            profile.identity.fingerprint().parse()?,
        );
        let config = WebSocketConfig::default()
            .read_buffer_size(4096)
            .write_buffer_size(0)
            .max_write_buffer_size(8192)
            .max_message_size(Some(2048))
            .max_frame_size(Some(2048));
        match client_async_with_config(request, tls, Some(config)).await {
            Ok((socket, _)) => Ok(Some(socket)),
            Err(Error::Http(reply)) if reply.status() == StatusCode::GONE => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    // Transport failures retry. Only a verified HTTP 410 ends this future.
    pub async fn until_revoked(&self, profile: &Enrollment, events: &SyncSender<Event>) {
        let mut failures = 0u32;
        loop {
            let trial = trial_pending(&self.trial_marker).then_some(self.trial_marker.as_path());
            match timeout(PULSE, self.connect(profile, trial.is_some())).await {
                Ok(Ok(None)) => return,
                Ok(Ok(Some(socket))) => {
                    let mut registered = None;
                    let _ = pump(socket, events, &mut registered, trial).await;
                    if let Some((at, public_ip)) = registered {
                        // Keep the last known direct-route candidate while the relay retries.
                        relay_status(events, false, public_ip).await;
                        if at.elapsed() >= Duration::from_secs(60) {
                            failures = 0;
                        }
                    }
                }
                _ => {}
            }
            let jitter = random::<1>().unwrap_or([255])[0];
            let seconds = (1u32 << failures).min(300);
            sleep(Duration::from_secs_f64(
                seconds as f64 * (0.8 + 0.2 * (jitter as f64 / 255.0)),
            ))
            .await;
            failures = (failures + 1).min(9);
        }
    }
}

// Incoming requests may be shed at capacity, but a missed IP or connection state
// would leave the broker stale until the next registration. Stop is cancellable.
async fn relay_status(events: &SyncSender<Event>, connected: bool, public_ip: String) {
    let mut event = Event::RelayConnected {
        connected,
        public_ip,
    };
    while let Err(TrySendError::Full(pending)) = events.try_send(event) {
        sleep(Duration::from_millis(10)).await;
        event = pending;
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Notice {
    Registered {
        #[serde(default, rename = "publicIp")]
        ip: Option<String>,
    },
    Open {
        channel: String,
        #[serde(default, rename = "controllerIp")]
        ip: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

async fn pump<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut socket: WebSocketStream<S>,
    events: &SyncSender<Event>,
    registered: &mut Option<(Instant, String)>,
    mut trial: Option<&Path>,
) -> Result<()> {
    let mut pulse = interval_at(Instant::now() + PULSE, PULSE);
    pulse.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_text = Instant::now();
    loop {
        let text = tokio::select! {
            _ = tokio::time::sleep_until(last_text + TIMEOUT) => return Ok(()),
            _ = pulse.tick() => {
                timeout(PULSE, socket.send(Message::text("ping"))).await??;
                if trial.is_some_and(|marker| !trial_pending(marker)) {
                    timeout(PULSE, socket.send(Message::text("commit-trial"))).await??;
                }
                continue;
            }
            message = socket.next() => match message {
                Some(Ok(Message::Text(message))) => message,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => return Ok(()),
            },
        };
        last_text = Instant::now();
        if text == "trial-committed" {
            trial = None;
            continue;
        }
        if text == "pong" {
            continue;
        }
        let ip = |value: Option<String>| {
            value
                .filter(|ip| ip.parse::<IpAddr>().is_ok())
                .unwrap_or_default()
        };
        match serde_json::from_str(&text)? {
            Notice::Registered { ip: public } => {
                let address = ip(public);
                *registered = Some((Instant::now(), address.clone()));
                relay_status(events, true, address).await;
            }
            Notice::Open {
                channel,
                ip: source,
            } if registered.is_some() && is_hex(&channel, 32) => {
                // A second agent registration would cancel these pending channels.
                // Keep the control socket open while the signed client takes each channel.
                let _ = events.try_send(Event::Open {
                    channel,
                    controller_ip: ip(source),
                });
            }
            _ => {}
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn control_only_emits_bounded_open_requests_after_registration() {
    use tokio_tungstenite::tungstenite::protocol::Role;
    let (a, b) = tokio::io::duplex(8192);
    let client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
    let (tx, rx) = std::sync::mpsc::sync_channel(12);
    let mut registered = None;
    let channel = "1".repeat(32);
    let open = serde_json::json!({"type":"open","channel":channel}).to_string();
    for text in [
        open.as_str(),
        r#"{"type":"registered","publicIp":"198.51.100.10"}"#,
        r#"{"type":"registered","publicIp":"198.51.100.11"}"#,
        r#"{"type":"open","channel":"invalid"}"#,
        "pong",
        open.as_str(),
    ] {
        server.send(Message::text(text.to_owned())).await.unwrap();
    }
    server.close(None).await.unwrap();
    timeout(
        Duration::from_secs(2),
        pump(client, &tx, &mut registered, None),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(rx.try_recv(), Ok(Event::RelayConnected { connected: true, public_ip }) if public_ip == "198.51.100.10")
    );
    assert!(
        matches!(rx.try_recv(), Ok(Event::RelayConnected { connected: true, public_ip }) if public_ip == "198.51.100.11")
    );
    assert_eq!(registered.unwrap().1, "198.51.100.11");
    assert!(matches!(rx.try_recv(), Ok(Event::Open { channel: value, .. }) if value == channel));
    assert!(rx.try_recv().is_err());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn trial_registration_repeats_commit_only_after_marker_clears_and_until_acknowledged() {
    use tokio_tungstenite::tungstenite::protocol::Role;
    let marker = std::env::temp_dir().join(format!(
        "rd-trial-{:x}.json",
        u64::from_ne_bytes(random().unwrap())
    ));
    std::fs::File::create_new(&marker).unwrap();
    assert_eq!(
        registration_path("ABC", trial_pending(&marker)),
        "/v1/sessions/ABC/trial-agent"
    );
    let (a, b) = tokio::io::duplex(8192);
    let client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
    let (tx, _rx) = std::sync::mpsc::sync_channel(1);
    let mut registered = None;
    let relay = async {
        server
            .send(Message::text(r#"{"type":"registered"}"#))
            .await
            .unwrap();
        for expected in ["ping", "ping", "commit-trial", "ping", "commit-trial"] {
            assert_eq!(
                server.next().await.unwrap().unwrap(),
                Message::text(expected)
            );
            if expected == "ping" {
                server.send(Message::text("pong")).await.unwrap();
                if trial_pending(&marker) {
                    std::fs::remove_file(&marker).unwrap();
                }
            }
        }
        server.send(Message::text("trial-committed")).await.unwrap();
        for _ in 0..2 {
            assert_eq!(server.next().await.unwrap().unwrap(), Message::text("ping"));
        }
        server.close(None).await.unwrap();
    };
    let (result, ()) = tokio::join!(pump(client, &tx, &mut registered, Some(&marker)), relay);
    result.unwrap();
    assert_eq!(
        registration_path("ABC", trial_pending(&marker)),
        "/v1/sessions/ABC/agent"
    );
}
