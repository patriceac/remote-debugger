//! Browser authorization uses a fresh loopback port, state, nonce and S256
//! verifier for every attempt. A registration stays bound to its first subject.
use crate::{
    Error, Result, check,
    http::{self, Endpoint},
    vault::Profile,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddr},
    os::windows::io::AsRawSocket,
    ptr,
    sync::atomic::AtomicBool,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    time::{Duration, sleep, timeout},
};
use windows_sys::{
    Win32::{
        Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    core::w,
};
use zeroize::{Zeroize, Zeroizing};

mod identity;
const INITIAL: &str = "dynamic_agent_client";
const ISSUER: &str = "https://auth.openai.com";
const START: &str = "https://auth.openai.com/api/accounts/authorize?";
const RESOURCE: &str = "https://api.openai.com/v1";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

pub(super) fn open_browser(url: &str) -> Result<()> {
    if !(url.starts_with(START) || url == "https://chatgpt.com/settings/usage")
        || url.contains('\0')
    {
        return Err(Error::Unavailable);
    }
    let url = url.encode_utf16().chain([0]).collect::<Vec<_>>();
    // SAFETY: only the fixed account pages above are reachable. Values in the
    // authorization query are percent-encoded. No token is put on the URL.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            w!("open"),
            url.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        Err(Error::Unavailable)
    } else {
        Ok(())
    }
}

fn random_string() -> Result<String> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
    let encoded = URL_SAFE_NO_PAD.encode(random);
    random.zeroize();
    Ok(encoded)
}

fn form(fields: &[(&str, &str)]) -> Zeroizing<Vec<u8>> {
    let mut body = Zeroizing::new(Vec::new());
    const HEX: &[u8] = b"0123456789ABCDEF";
    for (key, value) in fields {
        if !body.is_empty() {
            body.push(b'&');
        }
        body.extend_from_slice(key.as_bytes());
        body.push(b'=');
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                body.push(b);
            } else {
                body.extend_from_slice(&[b'%', HEX[(b >> 4) as usize], HEX[(b & 15) as usize]]);
            }
        }
    }
    body
}

fn unescape(raw: &str) -> Option<String> {
    let mut bytes = raw.bytes();
    let mut result = Vec::new();
    while let Some(c) = bytes.next() {
        result.push(match c {
            b'+' => b' ',
            b'%' => {
                let hi = char::from(bytes.next()?).to_digit(16)?;
                let lo = char::from(bytes.next()?).to_digit(16)?;
                (hi * 16 + lo) as u8
            }
            _ => c,
        });
    }
    String::from_utf8(result)
        .ok()
        .filter(|s| !s.chars().any(char::is_control))
}

struct Grant {
    client: String,
    code: Zeroizing<String>,
}

fn callback(line: &str, client: &str, state: &str) -> Option<Result<Grant>> {
    let mut parts = line.split(' ');
    if parts.next() != Some("GET") {
        return None;
    }
    let query = parts.next()?.strip_prefix("/auth/callback?")?;
    if !matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) || parts.next().is_some() {
        return None;
    }
    let mut values = BTreeMap::new();
    let mut duplicate = false;
    for field in query.split('&') {
        let (key, value) = field.split_once('=')?;
        if values.insert(unescape(key)?, unescape(value)?).is_some() {
            duplicate = true;
        }
    }
    if values.get("state")? != state {
        return None;
    }
    if duplicate || values.get("iss").is_some_and(|s| s != ISSUER) {
        return Some(Err(Error::SignIn));
    }
    if let Some(error) = values.get("error") {
        return Some(Err(if error == "access_denied" {
            Error::Restricted
        } else {
            Error::SignIn
        }));
    }
    let issued = values
        .remove("client_id")
        .unwrap_or_else(|| client.to_owned());
    let code = Zeroizing::new(values.remove("code").unwrap_or_default());
    if issued.trim().is_empty()
        || issued == INITIAL
        || client != INITIAL && issued != client
        || code.trim().is_empty()
    {
        return Some(Err(Error::SignIn));
    }
    Some(Ok(Grant {
        client: issued,
        code,
    }))
}

fn local_listener() -> Result<TcpListener> {
    let socket = TcpSocket::new_v4()?;
    let enabled = 1i32;
    // SAFETY: exclusive use is set before binding the ephemeral loopback port.
    if unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            ptr::addr_of!(enabled).cast(),
            size_of::<i32>() as i32,
        )
    } != 0
    {
        return Err(Error::Unavailable);
    }
    socket.bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    Ok(socket.listen(4)?)
}

async fn receive(
    mut stream: TcpStream,
    client: &str,
    state: &str,
    reply: &str,
) -> Option<Result<Grant>> {
    let mut buf = Zeroizing::new(vec![0u8; 16384]);
    let mut count = 0;
    while count < buf.len() {
        let n = stream.read(&mut buf[count..]).await.ok()?;
        if n == 0 {
            return None;
        }
        count += n;
        if !buf[..count].windows(4).any(|line| line == b"\r\n\r\n") {
            continue;
        }
        let text = std::str::from_utf8(&buf[..count]).ok()?;
        let grant = callback(text.split_once("\r\n")?.0, client, state);
        let body = if grant.is_some() { reply } else { "" };
        let response = format!(
            "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        return grant;
    }
    None
}

#[derive(Default, Deserialize)]
struct Tokens {
    #[serde(default)]
    id_token: String,
    scope: Option<String>,
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    token_type: String,
    #[serde(default)]
    expires_in: i32,
}
impl Drop for Tokens {
    fn drop(&mut self) {
        self.id_token.zeroize();
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}
impl Tokens {
    fn apply(&self, mut profile: Profile) -> Result<Profile> {
        if let Some(scope) = &self.scope {
            profile.scope.clone_from(scope);
        }
        profile.access_token.zeroize();
        profile.refresh_token.zeroize();
        profile.refresh_token.clone_from(&self.refresh_token);
        profile.expires =
            time::OffsetDateTime::now_utc().unix_timestamp() + i64::from(self.expires_in);
        profile.reconsent = !profile.allowed();
        if profile.reconsent {
            return Ok(profile);
        }
        if !self.token_type.eq_ignore_ascii_case("Bearer")
            || self.expires_in < 1
            || self.access_token.trim().is_empty()
            || self.refresh_token.trim().is_empty()
        {
            return Err(Error::SignIn);
        }
        profile.access_token.clone_from(&self.access_token);
        Ok(profile)
    }
}

async fn exchange(fields: &[(&str, &str)], retry: bool) -> Result<Option<Tokens>> {
    let reply = http::request(Endpoint::Token, Some(form(fields)), None).await?;
    if reply.status == 200 {
        return Ok(Some(serde_json::from_slice(&reply.body)?));
    }
    if reply.status >= 500 {
        return Err(Error::Unavailable);
    }
    let value: serde_json::Value = serde_json::from_slice(&reply.body)?;
    let error = value["error"]
        .as_str()
        .or_else(|| value["error"]["code"].as_str())
        .unwrap_or_default();
    if retry && error == "invalid_grant" {
        return Ok(None);
    }
    Err(match error {
        "invalid_grant"
        | "invalid_client"
        | "invalid_refresh_token"
        | "token_expired"
        | "refresh_token_expired"
        | "refresh_token_invalidated"
        | "refresh_token_reused" => Error::SignIn,
        "access_denied" => Error::Restricted,
        _ => Error::Unavailable,
    })
}

pub(super) async fn sign_in(
    host: &str,
    previous: Option<&Profile>,
    return_text: &str,
    cancel: &AtomicBool,
) -> Result<Profile> {
    let mut client = previous
        .map(|p| p.client_id.clone())
        .unwrap_or_else(|| INITIAL.into());
    for attempt in 0..2 {
        check(cancel)?;
        let state = random_string()?;
        let nonce = random_string()?;
        let verifier = Zeroizing::new(random_string()?);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let listener = local_listener()?;
        let redirect = format!("http://{}/auth/callback", listener.local_addr()?);
        let mut query = vec![
            ("client_id", client.as_str()),
            ("ext_agent_host_id", host),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("resource", RESOURCE),
            ("redirect_uri", &redirect),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge),
        ];
        if client == INITIAL {
            query.push(("agent_name_hint", "Remote Debugger"));
        }
        if previous.is_some_and(|p| p.reconsent) {
            query.push(("prompt", "consent"));
        }
        let url = form(&query);
        check(cancel)?;
        open_browser(&format!(
            "{START}{}",
            std::str::from_utf8(&url).map_err(|_| Error::Unavailable)?
        ))?;
        let grant = loop {
            let (stream, address) = listener.accept().await?;
            if address.ip().is_loopback()
                && let Ok(Some(grant)) = timeout(
                    Duration::from_secs(3),
                    receive(stream, &client, &state, return_text),
                )
                .await
            {
                break grant?;
            }
        };
        drop(listener);
        client = grant.client;
        let keys = http::request(Endpoint::Keys, None, None).await?;
        if keys.status != 200 {
            return Err(Error::Unavailable);
        }
        let Some(tokens) = exchange(
            &[
                ("client_id", &client),
                ("resource", RESOURCE),
                ("grant_type", "authorization_code"),
                ("code", &grant.code),
                ("code_verifier", &verifier),
                ("redirect_uri", &redirect),
            ],
            attempt == 0,
        )
        .await?
        else {
            continue;
        };
        let claims = identity::verify(&tokens.id_token, &keys.body, &client, &nonce)?;
        if previous.is_some_and(|p| p.subject != claims.sub) {
            return Err(Error::SignIn);
        }
        let mut profile = Profile::default();
        profile.client_id = client;
        profile.subject = claims.sub;
        profile.email = claims.email.unwrap_or_else(|| "ChatGPT".to_owned());
        profile.id_token.clone_from(&tokens.id_token);
        return tokens.apply(profile);
    }
    Err(Error::SignIn)
}

pub(super) async fn refresh(profile: &Profile) -> Result<Profile> {
    if profile.refresh_token.is_empty() {
        return Err(Error::SignIn);
    }
    exchange(
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &profile.client_id),
            ("refresh_token", &profile.refresh_token),
            ("resource", RESOURCE),
        ],
        false,
    )
    .await?
    .ok_or(Error::SignIn)?
    .apply(profile.clone())
}

pub(super) async fn revoke(profile: &Profile) -> Result<()> {
    if profile.refresh_token.is_empty() {
        return Ok(());
    }
    for attempt in 0..2 {
        let payload = form(&[
            ("client_id", &profile.client_id),
            ("token_type_hint", "refresh_token"),
            ("token", &profile.refresh_token),
        ]);
        if let Ok(reply) = http::request(Endpoint::Revoke, Some(payload), None).await {
            if reply.status == 200 {
                return Ok(());
            }
            if reply.status < 500 {
                break;
            }
        }
        if attempt == 0 {
            sleep(Duration::from_millis(500)).await;
        }
    }
    Err(Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_accepts_only_the_matching_request_and_registration() {
        let parse = |s: &str| callback(&format!("GET /auth/callback?{s} HTTP/1.1"), INITIAL, "n");
        assert!(parse("state=other&code=a").is_none());
        assert!(parse("state=n&code=a").unwrap().is_err());
        assert!(
            parse("state=n&code=a&code=b&client_id=foo")
                .unwrap()
                .is_err()
        );
        assert!(
            parse("state=n&code=x&client_id=foo&iss=https%3A%2F%2Fexample.invalid")
                .unwrap()
                .is_err()
        );
        let grant = parse("state=n&code=success%2Bfixture&client_id=foo")
            .unwrap()
            .unwrap();
        assert_eq!(grant.client, "foo");
        assert_eq!(grant.code.as_str(), "success+fixture");
        assert!(
            callback(
                "GET /auth/callback?state=n&code=a&client_id=foo HTTP/1.1",
                "existing",
                "n"
            )
            .unwrap()
            .is_err()
        );
    }
    #[test]
    fn restricted_grant_is_never_used_for_questions() {
        let mut tokens = Tokens::default();
        tokens.access_token = "fixture-access".into();
        tokens.scope = Some("openid profile".into());
        let p = tokens.apply(Profile::default()).unwrap();
        assert!(p.access_token.is_empty() && p.reconsent && !p.allowed());
    }
}
