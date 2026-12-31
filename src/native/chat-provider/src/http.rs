//! HTTPS requests are restricted to the same two origins and five endpoints
//! used by the desktop client. No redirect, cookie jar, custom host or logging.
use crate::{Error, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use tokio::{
    net::TcpStream,
    time::{Duration, timeout},
};
use zeroize::Zeroizing;

pub(super) const EVENT: usize = 4 * 1024 * 1024;
const AUTH: &str = "auth.openai.com";
const API: &str = "api.openai.com";
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Endpoint {
    Keys,
    Token,
    Revoke,
    Models,
    Responses,
}

pub(super) struct Response {
    pub status: u16,
    pub body: Zeroizing<Vec<u8>>,
    pub answer: Option<crate::responses::Answer>,
}

struct Sensitive(Zeroizing<Vec<u8>>);
impl AsRef<[u8]> for Sensitive {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

pub(super) async fn request(
    endpoint: Endpoint,
    body: Option<Zeroizing<Vec<u8>>>,
    bearer: Option<&str>,
) -> Result<Response> {
    let (host, path, method, limit) = match endpoint {
        Endpoint::Keys => (AUTH, "/.well-known/jwks.json", "GET", 128 * 1024),
        Endpoint::Token => (AUTH, "/api/accounts/oauth/token", "POST", 128 * 1024),
        Endpoint::Revoke => (AUTH, "/api/accounts/oauth/revoke", "POST", 128 * 1024),
        Endpoint::Models => (API, "/v1/models", "GET", EVENT),
        Endpoint::Responses => (API, "/v1/responses", "POST", 4 * EVENT),
    };
    if (method == "POST") != body.is_some() || (host == API) != bearer.is_some() {
        return Err(Error::Unavailable);
    }
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header(header::CONNECTION, "close")
        .header(header::USER_AGENT, "RemoteDebugger/0.12.7");
    if let Some(bearer) = bearer {
        let value = Zeroizing::new(format!("Bearer {bearer}"));
        let mut header = header::HeaderValue::from_str(&value).map_err(|_| Error::SignIn)?;
        header.set_sensitive(true);
        request = request.header(header::AUTHORIZATION, header);
    }
    if endpoint == Endpoint::Responses {
        request = request
            .header(header::ACCEPT, "text/event-stream")
            .header(header::CONTENT_TYPE, "application/json");
    } else if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let body = body
        .map(|b| Bytes::from_owner(Sensitive(b)))
        .unwrap_or_default();
    let request = request
        .body(Full::new(body))
        .map_err(|_| Error::Unavailable)?;
    let work = async {
        let tcp = TcpStream::connect((host, 443)).await?;
        let tls = native_tls::TlsConnector::new().map_err(|_| Error::Unavailable)?;
        let stream = tokio_native_tls::TlsConnector::from(tls)
            .connect(host, tcp)
            .await
            .map_err(|_| Error::Unavailable)?;
        let (mut client, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| Error::Unavailable)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let response = client
            .send_request(request)
            .await
            .map_err(|_| Error::Unavailable)?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(Error::Unavailable);
        }
        let limit = if host == API && status >= 400 {
            65536
        } else {
            limit
        };
        let mut body = Zeroizing::new(Vec::new());
        let mut incoming = response.into_body();
        let mut events = crate::responses::Events::default();
        while let Some(frame) = incoming.frame().await {
            if let Ok(chunk) = frame.map_err(|_| Error::Unavailable)?.into_data() {
                if endpoint == Endpoint::Responses && (200..300).contains(&status) {
                    if let Some(answer) = events.push(&chunk)? {
                        return Ok(Response {
                            status,
                            body,
                            answer: Some(answer),
                        });
                    }
                    continue;
                }
                if chunk.len() > limit - body.len() {
                    return Err(Error::InvalidReply);
                }
                body.extend_from_slice(&chunk);
            }
        }
        Ok(Response {
            status,
            body,
            answer: None,
        })
    };
    if host == AUTH {
        timeout(Duration::from_secs(20), work)
            .await
            .map_err(|_| Error::Unavailable)?
    } else {
        work.await
    }
}
