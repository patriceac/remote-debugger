//! One bounded, non-redirecting HTTP exchange per signed request. The caller's
//! cancellation drops the dispatcher, connection and body reader together.
use super::Reply;
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Full, Limited};
use hyper::{Method, Request, Uri, client::conn::http1, header::HeaderName, http::uri::Authority};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::{io, net::Ipv4Addr};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};
use tokio_native_tls::{TlsConnector, TlsStream};
use zeroize::Zeroizing;

pub(super) trait Duplex: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Duplex for T {}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidInput)
}

fn host(authority: &Authority) -> io::Result<&str> {
    let name = authority.host().trim_matches(['[', ']']);
    if name.is_empty() || authority.as_str().contains('@') || authority.port_u16() == Some(0) {
        return Err(invalid());
    }
    Ok(name)
}

async fn connect(authority: &Authority, port: u16) -> io::Result<TcpStream> {
    let socket =
        TcpStream::connect((host(authority)?, authority.port_u16().unwrap_or(port))).await?;
    socket.set_nodelay(true)?;
    Ok(socket)
}

// CONNECT carries only the host and port. Device signatures and any enrollment
// material are sent exclusively through the authenticated inner TLS channel.
async fn tunnel(socket: Box<dyn Duplex>, target: &Authority) -> io::Result<Box<dyn Duplex>> {
    let endpoint = format!("{}:{}", target.host(), target.port_u16().unwrap_or(443));
    let request = Request::connect(&endpoint)
        .header("host", &endpoint)
        .body(Empty::<Bytes>::new())
        .map_err(io::Error::other)?;
    let (mut client, conn) = http1::Builder::new()
        .max_buf_size(16384)
        .handshake(TokioIo::new(socket))
        .await
        .map_err(io::Error::other)?;
    let send = async move {
        let response = client
            .send_request(request)
            .await
            .map_err(io::Error::other)?;
        if !response.status().is_success() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    };
    let (_, parts) = tokio::try_join!(send, async {
        conn.without_shutdown().await.map_err(io::Error::other)
    })?;
    if !parts.read_buf.is_empty() {
        return Err(invalid());
    }
    Ok(parts.io.into_inner())
}

pub(super) async fn secure(
    authority: &Authority,
    proxy: Option<&str>,
) -> io::Result<TlsStream<Box<dyn Duplex>>> {
    let name = host(authority)?;
    let tls = TlsConnector::from(native_tls::TlsConnector::new().map_err(io::Error::other)?);
    let socket: Box<dyn Duplex> = if let Some(proxy) = proxy {
        let uri: Uri = proxy.parse().map_err(|_| invalid())?;
        let server = uri.authority().ok_or_else(invalid)?;
        let transport: Box<dyn Duplex> = match uri.scheme_str() {
            Some("http") => Box::new(connect(server, 80).await?),
            Some("https") => Box::new(
                tls.connect(host(server)?, connect(server, 443).await?)
                    .await
                    .map_err(io::Error::other)?,
            ),
            _ => return Err(invalid()),
        };
        tunnel(transport, authority).await?
    } else {
        Box::new(connect(authority, 443).await?)
    };
    tls.connect(name, socket).await.map_err(io::Error::other)
}

#[derive(Deserialize)]
struct Message {
    method: String,
    url: String,
    proxy: Option<String>,
    headers: Vec<(String, String)>,
    body: String,
}

impl Message {
    fn prepare(self, gateway: bool) -> io::Result<(Authority, Request<Full<Bytes>>)> {
        let uri: Uri = self.url.parse().map_err(|_| invalid())?;
        let authority = uri.authority().ok_or_else(invalid)?;
        let name = host(authority)?;
        if gateway {
            // OnGateway also binds both the discovery URL and every subsequent
            // control request to the selected router. Never resolve a DNS name here.
            if uri.scheme_str() != Some("http")
                || name.parse::<Ipv4Addr>().is_err()
                || self.proxy.is_some()
            {
                return Err(invalid());
            }
        } else if uri.scheme_str() != Some("https") || !uri.path().starts_with("/v1/") {
            return Err(invalid());
        }
        let method = match self.method.as_str() {
            "GET" if self.body.is_empty() => Method::GET,
            "POST" => Method::POST,
            _ => return Err(invalid()),
        };
        let mut builder = Request::builder()
            .method(method)
            .uri(uri.path_and_query().ok_or_else(invalid)?.as_str())
            .header("host", authority.as_str())
            .header("connection", "close");
        for (key, value) in self.headers {
            let key = HeaderName::from_bytes(key.as_bytes()).map_err(|_| invalid())?;
            let allowed = match key.as_str() {
                "content-type" => true,
                "soapaction" => gateway,
                "cache-control"
                | "x-device-certificate"
                | "x-device-time"
                | "x-device-nonce"
                | "x-device-signature"
                | "x-controller-time"
                | "x-controller-nonce"
                | "x-controller-proof" => !gateway,
                _ => false,
            };
            if !allowed {
                return Err(invalid());
            }
            builder = builder.header(key, value);
        }
        let encoded = Zeroizing::new(self.body);
        let body = STANDARD.decode(encoded.as_bytes()).map_err(|_| invalid())?;
        let request = builder
            .body(Full::new(Bytes::from(body)))
            .map_err(|_| invalid())?;
        Ok((authority.clone(), request))
    }
}

async fn exchange(
    socket: impl Duplex,
    request: Request<Full<Bytes>>,
    limit: usize,
) -> io::Result<Reply> {
    let (mut client, conn) = http1::Builder::new()
        .max_buf_size(16384)
        .handshake(TokioIo::new(socket))
        .await
        .map_err(io::Error::other)?;
    let response = async move {
        let response = client
            .send_request(request)
            .await
            .map_err(io::Error::other)?;
        let status = response.status();
        let body = Limited::new(response.into_body(), limit)
            .collect()
            .await
            .map_err(io::Error::other)?
            .to_bytes();
        let mut data = Vec::with_capacity(body.len() + 2);
        data.extend_from_slice(&status.as_u16().to_be_bytes());
        data.extend_from_slice(&body);
        Ok(data.into())
    };
    tokio::pin!(response);
    tokio::select! {
        result = &mut response => result,
        _ = conn => response.await,
    }
}

pub(super) async fn run(op: i32, handle: u64, input: Vec<u8>, arg: i32) -> io::Result<Reply> {
    let input = Zeroizing::new(input);
    if handle != 0
        || !matches!(op, 300 | 301)
        || !(1..=131072).contains(&arg)
        || input.len() > 262144
    {
        return Err(invalid());
    }
    let mut message: Message = serde_json::from_slice(&input).map_err(|_| invalid())?;
    let gateway = op == 301;
    let proxy = if gateway { None } else { message.proxy.take() };
    let (authority, request) = message.prepare(gateway)?;
    drop(input);
    if gateway {
        exchange(connect(&authority, 80).await?, request, arg as usize).await
    } else {
        exchange(
            secure(&authority, proxy.as_deref()).await?,
            request,
            arg as usize,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    fn signed() -> Message {
        Message {
            method: "POST".into(),
            url: "https://relay.example:8443/v1/access?sha256=abc".into(),
            proxy: None,
            headers: vec![("X-Device-Nonce".into(), "test".into())],
            body: STANDARD.encode([0xFE, 0x04, 0xFF]),
        }
    }

    #[test]
    fn rejects_downgrades_wrong_authority_and_relay_headers_at_the_gateway() {
        for url in [
            "http://relay.example/v1/access",
            "https://user@relay.example/v1/access",
        ] {
            let mut item = signed();
            item.url = url.into();
            assert!(item.prepare(false).is_err());
        }
        let mut item = signed();
        item.url = "http://192.168.1.1/control".into();
        assert!(item.prepare(true).is_err());
        let mut item = signed();
        item.headers.push(("Host".into(), "other.example".into()));
        assert!(item.prepare(false).is_err());
    }

    #[tokio::test]
    async fn signed_body_and_target_are_exact_and_responses_are_bounded() {
        for limit in [3, 4] {
            let (client, mut peer) = duplex(2048);
            let (_, request) = signed().prepare(false).unwrap();
            let server = async {
                let mut wire = vec![];
                while !wire.ends_with(b"\r\n\r\n") {
                    wire.push(peer.read_u8().await.unwrap());
                }
                let headers = String::from_utf8(wire).unwrap();
                assert!(headers.starts_with("POST /v1/access?sha256=abc HTTP/1.1\r\n"));
                assert!(headers.contains("host: relay.example:8443\r\n"));
                assert!(headers.contains("x-device-nonce: test\r\n"));
                let mut body = [0; 3];
                peer.read_exact(&mut body).await.unwrap();
                assert_eq!(body, [0xFE, 0x04, 0xFF]);
                peer.write_all(b"HTTP/1.1 410 Gone\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ngone\r\n0\r\n\r\n").await.unwrap();
            };
            let (result, ()) = tokio::join!(exchange(client, request, limit), server);
            if limit == 3 {
                assert!(result.is_err())
            } else {
                assert_eq!(result.unwrap().data, b"\x01\x9Agone")
            }
        }
    }

    #[tokio::test]
    async fn connect_only_sends_authority_then_yields_the_tunnel() {
        let (client, mut peer) = duplex(2048);
        let server = async {
            let mut wire = vec![];
            while !wire.ends_with(b"\r\n\r\n") {
                wire.push(peer.read_u8().await.unwrap());
            }
            assert_eq!(
                wire,
                b"CONNECT relay.example:443 HTTP/1.1\r\nhost: relay.example:443\r\n\r\n"
            );
            peer.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
            assert_eq!(peer.read_u8().await.unwrap(), 42);
        };
        let connect = async {
            let target = "relay.example".parse().unwrap();
            let mut stream = tunnel(Box::new(client), &target).await.unwrap();
            stream.write_u8(42).await.unwrap();
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(connect, server)
        })
        .await
        .unwrap();
    }
}
