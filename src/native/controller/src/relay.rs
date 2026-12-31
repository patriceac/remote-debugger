//! Outer HTTPS/WSS transport inherits Windows TLS trust. Opaque websocket
//! payloads still pass through a separate endpoint-pinned TLS connection.
use super::{denied, digest, enrollment::Enrollment, invalid, is_hex};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, StatusCode, client::conn::http1, header::HeaderName};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    net::TcpStream,
    time::{Instant, sleep_until, timeout},
};
use tokio_native_tls::{TlsConnector, TlsStream};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use zeroize::Zeroizing;

pub(super) struct Network {
    pub profile: Enrollment,
    pub approved: std::sync::RwLock<std::collections::HashMap<String, String>>,
    // A discovery snapshot started before an unpair must not be installed
    // after the confirmed, newer roster.
    pub roster_gate: tokio::sync::RwLock<()>,
    pub roster_revision: std::sync::atomic::AtomicU64,
    tls: TlsConnector,
    revoked: AtomicBool,
}

type Socket = WebSocketStream<TlsStream<TcpStream>>;

/// Both the standalone controller and the host carry at most one 64 KiB
/// encrypted relay message at a time. Never accept oversized fragments.
pub fn relay_websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(8192)
        .write_buffer_size(0)
        .max_write_buffer_size(256 * 1024)
        .max_message_size(Some(65536))
        .max_frame_size(Some(65536))
}

pub(super) const WINDOWS_ORIGIN: &str = "https://remote-debugger-relay.pmelekian.workers.dev";
const JOBS: &str = "/v1/windows/jobs";
const CATALOG: &str = "/v1/windows/jobs/catalog";

fn catalog_post(suffix: &str) -> bool {
    if matches!(suffix, "/start" | "/commit" | "/remove") {
        return true;
    }
    let Some((hash, index)) = suffix.strip_prefix('/').and_then(|s| s.split_once('/')) else {
        return false;
    };
    is_hex(hash, 64)
        && !hash.bytes().any(|b| b.is_ascii_lowercase())
        && index
            .parse::<u16>()
            .is_ok_and(|n| n < 512 && n.to_string() == index)
}

pub(super) fn expired(_: tokio::time::error::Elapsed) -> io::Error {
    io::ErrorKind::TimedOut.into()
}

pub(super) fn roster_body(local: &str, remove: Option<&str>) -> io::Result<Vec<u8>> {
    if !is_hex(local, 64) {
        return Err(denied());
    }
    let mut body = json!({"controllerFingerprint":local.to_ascii_uppercase()});
    if let Some(target) = remove {
        if !is_hex(target, 64) || local.eq_ignore_ascii_case(target) {
            return Err(denied());
        }
        body["remove"] = json!(target.to_ascii_uppercase());
    }
    Ok(serde_json::to_vec(&body)?)
}

impl Network {
    pub fn new(profile: Enrollment) -> io::Result<Self> {
        Ok(Self {
            profile,
            approved: Default::default(),
            roster_gate: Default::default(),
            roster_revision: Default::default(),
            tls: native_tls::TlsConnector::new()
                .map_err(io::Error::other)?
                .into(),
            revoked: AtomicBool::new(false),
        })
    }

    pub fn check(&self) -> io::Result<()> {
        self.checked_key().map(drop)
    }

    pub fn checked_key(&self) -> io::Result<p256::SecretKey> {
        if self.revoked.load(Ordering::Acquire) {
            return Err(denied());
        }
        self.profile.key()
    }

    fn authority(&self) -> io::Result<&str> {
        self.profile
            .origin
            .authority()
            .map(|a| a.as_str())
            .ok_or_else(denied)
    }

    async fn tls(&self) -> io::Result<TlsStream<TcpStream>> {
        let uri = &self.profile.origin;
        let host = uri.host().ok_or_else(denied)?.trim_matches(['[', ']']);
        let stream = TcpStream::connect((host, uri.port_u16().unwrap_or(443))).await?;
        stream.set_nodelay(true)?;
        self.tls
            .connect(host, stream)
            .await
            .map_err(io::Error::other)
    }

    fn headers(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        controller: bool,
    ) -> io::Result<Vec<(&'static str, String)>> {
        self.check()?;
        let mut result = self
            .profile
            .identity
            .as_ref()
            .ok_or_else(denied)?
            .headers(method, path, body, None)?
            .to_vec();
        if controller {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_secs()
                .to_string();
            let nonce = hex::encode_upper(rand::random::<[u8; 32]>());
            let proof = self.profile.sign(
                &nonce,
                &self.profile.group_id,
                "support.relay",
                &digest(format!("{time}\n{path}")),
            )?;
            result.extend([
                ("X-Controller-Time", time),
                ("X-Controller-Nonce", nonce),
                ("X-Controller-Proof", proof),
            ]);
        }
        Ok(result)
    }

    async fn http(
        &self,
        path: &str,
        body: Option<Vec<u8>>,
        controller: bool,
        limit: usize,
    ) -> io::Result<(StatusCode, Bytes)> {
        let seconds = if path.starts_with(JOBS) {
            30
        } else if path.starts_with("/v1/pair/") {
            10
        } else {
            4
        };
        timeout(Duration::from_secs(seconds), async {
            let method = if body.is_some() { "POST" } else { "GET" };
            let body = body.unwrap_or_default();
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header("Host", self.authority()?)
                .header("Cache-Control", "no-store")
                .header("Connection", "close");
            if method == "POST" {
                request = request.header("Content-Type", "application/json");
            }
            for (name, value) in self.headers(method, path, &body, controller)? {
                request = request.header(name, value);
            }
            let tls = TokioIo::new(self.tls().await?);
            let (mut client, conn) = http1::Builder::new()
                .max_buf_size(16384)
                .handshake(tls)
                .await
                .map_err(io::Error::other)?;
            let request = request
                .body(Full::new(Bytes::from(body)))
                .map_err(io::Error::other)?;
            let response = async move {
                let response = client
                    .send_request(request)
                    .await
                    .map_err(io::Error::other)?;
                let status = response.status();
                if status.is_client_error() || status.is_server_error() {
                    discovery_log!(
                        "HTTP {} status={}",
                        if path.starts_with(CATALOG) {
                            CATALOG
                        } else {
                            path.split('?').next().unwrap_or_default()
                        },
                        status.as_u16()
                    );
                }
                let bytes = Limited::new(response.into_body(), limit)
                    .collect()
                    .await
                    .map_err(io::Error::other)?
                    .to_bytes();
                Ok((status, bytes))
            };
            tokio::pin!(response);
            tokio::select! {
                result = &mut response => result,
                _ = conn => response.await,
            }
        })
        .await
        .map_err(expired)?
    }

    async fn json(&self, path: &str, payload: Option<Vec<u8>>, limit: usize) -> io::Result<Value> {
        let (status, bytes) = self.http(path, payload, true, limit).await?;
        match status {
            StatusCode::OK => Ok(serde_json::from_slice(&bytes)?),
            StatusCode::GONE if path.starts_with("/v1/roster?") => {
                self.revoked.store(true, Ordering::Release);
                Err(denied())
            }
            StatusCode::GONE | StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => Err(denied()),
            _ => Err(io::Error::other("Private network unavailable.")),
        }
    }

    pub async fn phone_post(&self, action: &str, body: Vec<u8>) -> io::Result<Value> {
        if !matches!(
            action,
            "invite" | "installer" | "poll" | "claim" | "approve" | "cancel"
        ) || body.len() > if action == "approve" { 8800 } else { 2048 }
        {
            return Err(denied());
        }
        let mut path = format!("/v1/pair/{action}");
        let signed = action != "cancel";
        if signed {
            path.push_str("?sha256=");
            path.push_str(&digest(&body));
        }
        let (status, data) = self.http(&path, Some(body), signed, 16384).await?;
        match status {
            StatusCode::NOT_FOUND | StatusCode::CONFLICT | StatusCode::GONE => {
                Err(io::ErrorKind::NotFound.into())
            }
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => Err(denied()),
            _ if status.is_success() && !signed => Ok(Value::Null),
            StatusCode::OK => Ok(serde_json::from_slice(&data)?),
            _ => Err(io::Error::other("Phone pairing unavailable.")),
        }
    }

    pub async fn roster(&self) -> io::Result<Value> {
        self.exchange_roster(None).await
    }

    pub async fn exchange_roster(&self, remove: Option<&str>) -> io::Result<Value> {
        let body = roster_body(self.profile.fingerprint(), remove)?;
        let path = format!("/v1/roster?sha256={}", digest(&body));
        self.json(&path, Some(body), 128 * 1024).await
    }

    pub async fn approve_windows(&self, device: &Value) -> io::Result<()> {
        let local = self.profile.fingerprint();
        let row = super::roster(&json!({"devices":[device]}), local)?
            .pop()
            .filter(|row| row.platform == "windows")
            .ok_or_else(denied)?;
        let body = serde_json::to_vec(&json!({
            "controllerFingerprint":local,
            "approve":{"name":row.name, "fingerprint":row.fingerprint, "platform":row.platform}
        }))?;
        let path = format!("/v1/roster?sha256={}", digest(&body));
        let (status, data) = self.http(&path, Some(body), true, 128 * 1024).await?;
        if status == StatusCode::GONE {
            self.revoked.store(true, Ordering::Release);
            self.profile.mark_removed()?;
        }
        if status != StatusCode::OK
            || !super::roster(&serde_json::from_slice(&data)?, local)?
                .iter()
                .any(|d| d.fingerprint == row.fingerprint && d.platform == row.platform)
        {
            return Err(denied());
        }
        self.check()
    }

    pub async fn clients(&self) -> io::Result<Value> {
        self.json("/v1/clients", None, 16 * 1024).await
    }

    pub async fn update_reports(&self) -> io::Result<Value> {
        if self.profile.origin.to_string().trim_end_matches('/') != WINDOWS_ORIGIN {
            return Err(denied());
        }
        self.json("/v1/windows/status", None, 512 * 1024).await
    }

    pub async fn maintenance_request(
        &self,
        suffix: &str,
        body: Option<Vec<u8>>,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Bytes> {
        if self.profile.relay_url.trim_end_matches('/') != WINDOWS_ORIGIN {
            return Err(io::Error::other(
                "Private Windows maintenance is unavailable.",
            ));
        }
        let expected = match (suffix, body.is_some()) {
            ("/status" | "/software.json" | "/latest.json" | "/catalog", false) => StatusCode::OK,
            ("" | "/cancel", true) => StatusCode::NO_CONTENT,
            (route, true) if route.strip_prefix("/catalog").is_some_and(catalog_post) => {
                StatusCode::NO_CONTENT
            }
            _ => return Err(denied()),
        };
        let path = format!("{JOBS}{suffix}");
        let (status, data) = tokio::select! {
            biased;
            _ = async {
                while !cancelled() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } => return Err(io::ErrorKind::Interrupted.into()),
            response = self.http(&path, body, true, 1024 * 1024) => response?,
        };
        if status == StatusCode::CONFLICT {
            return Err(io::Error::other(
                "The job is already running, completed or superseded. Refresh the PC status.",
            ));
        }
        if status != expected {
            return Err(io::Error::other("Maintenance request refused."));
        }
        self.check()?;
        Ok(data)
    }

    pub async fn ticket(&self, target: Option<&str>) -> io::Result<Zeroizing<String>> {
        let (path, body) = match target {
            None => ("/v1/discover", json!({})),
            Some(id) if is_hex(id, 64) => {
                ("/v1/grant", json!({"fingerprint":id.to_ascii_uppercase()}))
            }
            _ => return Err(denied()),
        };
        let mut payload = self
            .json(path, Some(serde_json::to_vec(&body)?), 4096)
            .await?;
        let Value::String(ticket) = payload["ticket"].take() else {
            return Err(denied());
        };
        if !is_hex(&ticket, 64) {
            return Err(denied());
        }
        Ok(Zeroizing::new(ticket))
    }

    pub async fn access(&self, fingerprint: &str) -> io::Result<()> {
        if !is_hex(fingerprint, 64) || fingerprint.eq_ignore_ascii_case(self.profile.fingerprint())
        {
            return Err(denied());
        }
        let call = async |id: &str, controller| {
            let data =
                serde_json::to_vec(&json!({"fingerprint":id.to_ascii_uppercase(),"mobile":false}))?;
            self.http("/v1/access", Some(data), controller, 4096)
                .await
                .map(|p| p.0)
        };
        match call(fingerprint, true).await? {
            StatusCode::NO_CONTENT => Ok(()),
            StatusCode::GONE => {
                match call(self.profile.fingerprint(), false).await {
                    Ok(StatusCode::GONE) => {
                        self.revoked.store(true, Ordering::Release);
                        let _ = self.profile.mark_removed();
                    }
                    Ok(StatusCode::NO_CONTENT) if self.check().is_ok() => {
                        let _ = crate::saved::remove_peer(&self.profile.root, fingerprint);
                    }
                    _ => (),
                }
                Err(denied())
            }
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => Err(denied()),
            _ => Err(io::Error::other("Could not verify device access.")),
        }
    }

    pub async fn websocket(&self, support_id: &str) -> io::Result<DuplexStream> {
        let id = super::discovery::session_id(support_id)?;
        let path = format!("/v1/sessions/{id}/connect");
        let mut request = format!("wss://{}{path}", self.authority()?)
            .into_client_request()
            .map_err(io::Error::other)?;
        for (name, value) in self.headers("GET", &path, &[], true)? {
            let mut v = hyper::header::HeaderValue::from_str(&value).map_err(io::Error::other)?;
            v.set_sensitive(true);
            request.headers_mut().insert(
                HeaderName::from_bytes(name.as_bytes()).map_err(io::Error::other)?,
                v,
            );
        }
        let (mut ws, _) =
            client_async_with_config(request, self.tls().await?, Some(relay_websocket_config()))
                .await
                .map_err(|_| io::Error::other("Internet session unavailable."))?;
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(ready))) if ready == "ready" => break,
                Some(Ok(Message::Ping(_))) => ws.flush().await.map_err(io::Error::other)?,
                Some(Ok(Message::Pong(_))) => (),
                _ => return Err(invalid("Relay did not confirm the requested session.")),
            }
        }
        Ok(relay_stream(ws))
    }
}

#[test]
fn catalog_posts_are_limited_to_actions_and_canonical_chunk_paths() {
    let hash = "A".repeat(64);
    for action in ["/start", "/commit", "/remove"] {
        assert!(catalog_post(action));
    }
    assert!(catalog_post(&format!("/{hash}/511")));
    for index in ["512", "+1", "01", "0?other", "../remove"] {
        assert!(!catalog_post(&format!("/{hash}/{index}")));
    }
    assert!(!catalog_post(&format!("/{}/0", hash.to_lowercase())));
}

/// Convert an authenticated, already acknowledged relay channel to an
/// ordered byte stream. Dropping the stream tears down the bridge.
pub fn relay_stream(mut ws: Socket) -> DuplexStream {
    let (socket, bridge) = tokio::io::duplex(128 * 1024);
    tokio::spawn(async move {
        let _ = pump(&mut ws, bridge).await;
        let _ = timeout(Duration::from_secs(2), ws.close(None)).await;
    });
    socket
}

async fn pump(ws: &mut Socket, mut stream: DuplexStream) -> io::Result<()> {
    let mut buffer = vec![0u8; 65536];
    let mut start = Instant::now();
    let mut sent = 0;
    let mut ping =
        tokio::time::interval_at(start + Duration::from_secs(20), Duration::from_secs(20));
    loop {
        tokio::select! {
            read = stream.read(&mut buffer) => {
                let n = read?;
                if n == 0 { return Ok(()); }
                if sent + n > 1024*1024 {
                    sleep_until(start + Duration::from_millis(100)).await;
                    sent = 0;
                    start = Instant::now();
                }
                ws.send(Message::Binary(Bytes::copy_from_slice(&buffer[..n]))).await.map_err(io::Error::other)?;
                sent += n;
            }
            next = ws.next() => match next {
                Some(Ok(Message::Binary(data))) => stream.write_all(&data).await?,
                Some(Ok(Message::Ping(_))) => ws.flush().await.map_err(io::Error::other)?,
                Some(Ok(Message::Pong(_))) => (),
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                _ => return Err(invalid("Invalid encrypted relay message.")),
            },
            _ = ping.tick() => ws.send(Message::Ping(Bytes::new())).await.map_err(io::Error::other)?,
        }
    }
}
