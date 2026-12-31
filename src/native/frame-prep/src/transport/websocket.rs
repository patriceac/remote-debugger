//! Signed WSS relay channels. Only the HTTP status of a failed upgrade crosses
//! back to the host. A caller never follows a redirect with signed headers.
use super::{
    Reply,
    http::{Duplex, secure},
    next_id,
};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    io,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{sync::Mutex as AsyncMutex, task::JoinHandle};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{
        Error, Message,
        client::IntoClientRequest,
        handshake::client::Request,
        http::{HeaderName, HeaderValue},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};
use zeroize::Zeroizing;

const CONNECT: i32 = 200;
const SEND: i32 = 201;
const RECEIVE: i32 = 202;
const CLOSE_OUTPUT: i32 = 203;

type Socket = WebSocketStream<Box<dyn Duplex>>;
type Sender = Arc<AsyncMutex<SplitSink<Socket, Message>>>;

struct Channel {
    incoming: AsyncMutex<SplitStream<Socket>>,
    outgoing: Sender,
    heartbeat: JoinHandle<()>,
}
impl Drop for Channel {
    fn drop(&mut self) {
        self.heartbeat.abort();
    }
}

static SOCKETS: LazyLock<Mutex<HashMap<u64, Arc<Channel>>>> = LazyLock::new(Mutex::default);

#[derive(Deserialize)]
struct Connect {
    uri: String,
    headers: HashMap<String, String>,
    proxy: Option<String>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn upgrade(uri: &str, headers: HashMap<String, String>) -> io::Result<Request> {
    let mut request = uri.into_client_request().map_err(|_| invalid())?;
    if request.uri().scheme_str() != Some("wss")
        || !request.uri().path().starts_with("/v1/sessions/")
        || request
            .uri()
            .authority()
            .is_none_or(|a| a.as_str().contains('@'))
    {
        return Err(invalid());
    }
    for (name, value) in headers {
        let value = Zeroizing::new(value);
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?;
        if !name.as_str().starts_with("x-") {
            return Err(invalid());
        }
        let mut header = HeaderValue::from_str(&value).map_err(|_| invalid())?;
        header.set_sensitive(true);
        request.headers_mut().insert(name, header);
    }
    Ok(request)
}

async fn connect(input: Vec<u8>) -> io::Result<Reply> {
    let args: Connect = serde_json::from_slice(&Zeroizing::new(input)).map_err(|_| invalid())?;
    let request = upgrade(&args.uri, args.headers)?;
    let tls = secure(
        request.uri().authority().ok_or_else(invalid)?,
        args.proxy.as_deref(),
    )
    .await?;
    handshake(request, Box::new(tls)).await
}

async fn handshake(request: Request, stream: Box<dyn Duplex>) -> io::Result<Reply> {
    let config = rd_controller::relay_websocket_config();
    match client_async_with_config(request, stream, Some(config)).await {
        Ok((socket, _)) => {
            let handle = next_id();
            SOCKETS
                .lock()
                .unwrap()
                .insert(handle, Arc::new(Channel::new(socket)));
            Ok(Reply {
                handle,
                data: Vec::new(),
            })
        }
        // The agent must distinguish a revoked membership (410) from a
        // transient outage. Never propagate the response body or headers.
        Err(Error::Http(response)) => Ok(response.status().as_u16().to_le_bytes().to_vec().into()),
        Err(_) => Err(invalid()),
    }
}

impl Channel {
    fn new(socket: Socket) -> Self {
        let (sink, source) = socket.split();
        let outgoing = Arc::new(AsyncMutex::new(sink));
        let sender = outgoing.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(20)).await;
                if sender
                    .lock()
                    .await
                    .send(Message::Ping(Default::default()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            incoming: AsyncMutex::new(source),
            outgoing,
            heartbeat,
        }
    }

    async fn receive(&self) -> io::Result<Reply> {
        let mut incoming = self.incoming.lock().await;
        loop {
            let item = incoming.next().await.transpose().map_err(|_| invalid())?;
            let (kind, bytes) = match item {
                Some(Message::Text(text)) if text.len() <= 2048 => (0, text.into()),
                Some(Message::Binary(data)) => (1, data),
                // Tungstenite queues a pong on read and flushes it on the next
                // poll. Never wait here for a potentially blocked data sender.
                Some(Message::Ping(_) | Message::Pong(_)) => continue,
                Some(Message::Close(_)) | None => {
                    self.heartbeat.abort();
                    // A received Close already queued the acknowledgement.
                    let _ = self.outgoing.lock().await.flush().await;
                    return Ok(vec![2].into());
                }
                _ => return Err(invalid()),
            };
            let mut frame = Vec::with_capacity(bytes.len() + 1);
            frame.push(kind);
            frame.extend_from_slice(&bytes);
            return Ok(frame.into());
        }
    }

    async fn send(&self, message: Message) -> io::Result<Reply> {
        self.outgoing
            .lock()
            .await
            .send(message)
            .await
            .map_err(|_| invalid())?;
        Ok(Reply::default())
    }
}

pub(super) async fn run(op: i32, handle: u64, input: Vec<u8>, arg: i32) -> io::Result<Reply> {
    if op == CONNECT && handle == 0 && input.len() <= 128 * 1024 {
        return connect(input).await;
    }
    let socket = SOCKETS
        .lock()
        .unwrap()
        .get(&handle)
        .cloned()
        .ok_or(io::ErrorKind::NotConnected)?;
    match op {
        SEND if arg == 0 && input.len() <= 2048 => {
            let text = String::from_utf8(input).map_err(|_| invalid())?;
            socket.send(Message::Text(text.into())).await
        }
        SEND if arg == 1 && input.len() <= 65536 => {
            socket.send(Message::Binary(input.into())).await
        }
        RECEIVE => socket.receive().await,
        CLOSE_OUTPUT => {
            socket.heartbeat.abort();
            let code = CloseCode::from(u16::try_from(arg).map_err(|_| invalid())?);
            socket
                .send(Message::Close(Some(CloseFrame {
                    code,
                    reason: Default::default(),
                })))
                .await
        }
        _ => Err(invalid()),
    }
}

pub(super) fn close(handle: u64) {
    SOCKETS.lock().unwrap().remove(&handle);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[tokio::test]
    async fn signed_upgrade_requires_wss_and_returns_only_the_revocation_status() {
        use tokio::io::AsyncWriteExt;

        let session = "wss://relay.example/v1/sessions/0123456789ABCDEF/connect";
        let request = upgrade(
            session,
            HashMap::from([("X-Device-Nonce".into(), "example".into())]),
        )
        .unwrap();
        assert!(request.headers()["x-device-nonce"].is_sensitive());
        assert!(upgrade(&session.replace("wss:", "ws:"), HashMap::new()).is_err());
        assert!(
            upgrade(
                session,
                HashMap::from([("Host".into(), "other.example".into())])
            )
            .is_err()
        );
        let (client, mut peer) = tokio::io::duplex(4096);
        peer.write_all(b"HTTP/1.1 410 Gone\r\nContent-Length: 6\r\n\r\nsecret")
            .await
            .unwrap();
        let reply = handshake(request, Box::new(client)).await.unwrap();
        assert_eq!(reply.handle, 0);
        assert_eq!(reply.data, 410u16.to_le_bytes());
    }

    #[tokio::test]
    async fn relay_handles_ping_text_binary_and_ordered_close_in_memory() {
        let (a, b) = tokio::io::duplex(128 * 1024);
        let client = Socket::from_raw_socket(
            Box::new(a),
            Role::Client,
            Some(rd_controller::relay_websocket_config()),
        )
        .await;
        let mut peer = Socket::from_raw_socket(Box::new(b), Role::Server, None).await;
        let channel = Channel::new(client);
        peer.send(Message::Ping(vec![5].into())).await.unwrap();
        peer.send(Message::Text("ready".into())).await.unwrap();
        assert_eq!(channel.receive().await.unwrap().data, b"\0ready");
        assert_eq!(
            peer.next().await.unwrap().unwrap(),
            Message::Pong(vec![5].into())
        );
        let body = vec![8; 65536];
        channel
            .send(Message::Binary(body.clone().into()))
            .await
            .unwrap();
        channel.send(Message::Close(None)).await.unwrap();
        assert_eq!(
            peer.next().await.unwrap().unwrap(),
            Message::Binary(body.into())
        );
        assert!(matches!(peer.next().await, Some(Ok(Message::Close(_)))));
        peer.flush().await.unwrap();
        assert_eq!(channel.receive().await.unwrap().data, [2]);
    }
}
