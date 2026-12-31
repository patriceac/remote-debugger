//! The explicit `cli pair` command issues a standalone grant. It never
//! publishes, resumes, or replaces an active viewer's leased connection.
use super::{Credential, pair_grant};
use crate::{
    Controller, Peer, denied, digest, discovery, enrollment, invalid, preferences,
    relay::expired,
    saved::Saved,
    transport::{self, Channel, Duplex, Route},
    wire,
};
use serde_json::{Value, json};
use std::{io, path::Path, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        self, DigitallySignedStruct, SignatureScheme,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        crypto::{self, WebPkiSupportedAlgorithms},
        pki_types::{CertificateDer, ServerName, UnixTime},
    },
};
use zeroize::Zeroizing;

// Manual pairing may have no discovery result or user pin. This provisional
// TLS channel is only for the existing PAKE exchange. The actual leaf hash
// is bound to the transcript before a grant can be accepted or saved.
#[derive(Debug)]
struct FirstContact(WebPkiSupportedAlgorithms);
impl ServerCertVerifier for FirstContact {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(msg, cert, sig, &self.0)
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(msg, cert, sig, &self.0)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

fn resumable(old: &Saved<'_>, peer: &Peer) -> bool {
    !peer.support_id.is_empty()
        && old.native_lease.is_empty()
        && old.fingerprint.eq_ignore_ascii_case(&peer.fingerprint)
        && (peer.platform != "android" || old.host.eq_ignore_ascii_case(&peer.support_id))
}

async fn request(route: &Route, request: &wire::Request<'_>) -> io::Result<Value> {
    let (mut client, _) = route.open(false).await?;
    wire::send(&mut client, request).await?;
    wire::reply(&mut client, &request.id).await
}

async fn cancelled(check: &dyn Fn() -> bool) {
    while !check() {
        sleep(Duration::from_millis(25)).await;
    }
}

impl Controller {
    pub fn approve_windows(&self, device: &Value, check: &dyn Fn() -> bool) -> io::Result<()> {
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                _ = cancelled(check) => Err(io::ErrorKind::Interrupted.into()),
                result = self.network.approve_windows(device) => result,
            }
        })
    }

    async fn provisional(&self, peer: &mut Peer) -> io::Result<Channel> {
        if !peer.fingerprint.is_empty() {
            return Err(denied());
        }
        let verifier = FirstContact(transport::provider().signature_verification_algorithms);
        let config = transport::tls_config(self.network.checked_key()?, Arc::new(verifier))?;
        let name = ServerName::try_from("RemoteDebugger").map_err(|_| denied())?;
        let connector = TlsConnector::from(Arc::new(config));
        let handshake =
            async |socket: Box<dyn Duplex>| connector.connect(name.clone(), socket).await;
        let direct = async {
            let socket = TcpStream::connect((peer.host.as_str(), peer.port)).await?;
            socket.set_nodelay(true)?;
            handshake(Box::new(socket)).await
        };
        let channel = if peer.support_id.is_empty() {
            direct.await?
        } else if !peer.host.is_empty()
            && let Ok(Ok(channel)) = timeout(Duration::from_secs(5), direct).await
        {
            channel
        } else {
            handshake(Box::new(self.network.websocket(&peer.support_id).await?)).await?
        };
        let leaf = channel
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or_else(denied)?;
        peer.fingerprint = digest(leaf.as_ref());
        Ok(channel)
    }

    pub fn pair_saved(
        &self,
        mut peer: Peer,
        code: Option<&str>,
        machine: &str,
        path: &Path,
        check: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        self.check_role()?;
        // Avoid opening a session when the requested destination is already
        // in use. Publication checks the actual file handle again after I/O.
        match enrollment::read(path) {
            Ok(raw) if !Saved::parse(&raw)?.native_lease.is_empty() => return Err(denied()),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => (),
        }
        if self.lan_only() != code.is_some() {
            return Err(denied());
        }
        if let Some(code) = code {
            Credential::Code(code).parts()?;
            if !peer.support_id.is_empty() {
                return Err(denied());
            }
        } else {
            peer.support_id = discovery::display_id(&peer.support_id)?;
            if peer.host.eq_ignore_ascii_case(&peer.support_id) {
                peer.host.clear();
                peer.port = 0;
            }
        }
        if !peer.host.is_empty() {
            peer.host = preferences::host(&peer.host)?;
            if peer.port == 0 {
                return Err(invalid("Invalid pairing port."));
            }
        } else if self.lan_only() {
            return Err(invalid("Missing pairing host."));
        }
        let binary = enrollment::binary()?;
        let profile = &self.network.profile;
        let old = if self.lan_only() || peer.fingerprint.is_empty() {
            None
        } else {
            enrollment::read(&profile.root.join("controller.connection")).ok()
        };
        let resume = old
            .as_deref()
            .and_then(|bytes| Saved::parse(bytes).ok())
            .filter(|saved| resumable(saved, &peer));
        if let Some(saved) = &resume
            && peer.host.is_empty()
            && saved.direct_port != 0
            && saved.direct_host.parse().is_ok_and(|ip| {
                discovery::lan_address(ip, &discovery::interfaces().unwrap_or_default())
            })
        {
            peer.host = saved.direct_host.to_owned();
            peer.port = saved.direct_port;
        }
        self.runtime.block_on(async {
            let run = async {
                let provisional = if peer.fingerprint.is_empty() {
                    Some(
                        timeout(Duration::from_secs(30), self.provisional(&mut peer))
                            .await
                            .map_err(expired)??,
                    )
                } else {
                    None
                };
                let wan = (!self.lan_only())
                    .then(|| discovery::wan(&profile.root, &peer.fingerprint))
                    .flatten();
                let route = Route::from_saved(self.network.clone(), peer, wan.clone())?;
                let peer = &route.peer;
                let establish = async {
                    route.require().await?;
                    if let Some(old) = &resume {
                        let query = wire::Request::new(
                            "session.heartbeat",
                            old.token,
                            binary,
                            json!({}),
                            10,
                        );
                        match timeout(Duration::from_secs(10), request(&route, &query))
                            .await
                            .map_err(expired)?
                        {
                            Ok(data) if data["session"]["connected"] == true => {
                                return Ok((
                                    Zeroizing::new(old.token.to_owned()),
                                    old.platform == "android",
                                ));
                            }
                            Ok(_) => (),
                            Err(error)
                                if wire::remote_error_code(&error) == Some("access_denied") => {}
                            Err(error) => return Err(error),
                        }
                    }
                    let mut tls = match provisional {
                        Some(tls) => tls,
                        None => route.open(false).await?.0,
                    };
                    let ticket;
                    let credential = if let Some(code) = code {
                        Credential::Code(code)
                    } else {
                        ticket = self.network.ticket(Some(&peer.fingerprint)).await?;
                        Credential::Ticket(&ticket)
                    };
                    pair_grant(&mut tls, credential, &peer.fingerprint, binary, machine).await
                };
                let budget = Duration::from_secs(if peer.platform == "android" { 60 } else { 30 });
                let (token, android) = tokio::select! {
                    biased;
                    error = route.watch() => return Err(error),
                    result = timeout(budget, establish) => result.map_err(expired)??,
                };
                let relay = !peer.support_id.is_empty();
                let mut direct = (peer.host.clone(), peer.port);
                if relay {
                    let query = wire::Request::new(
                        "connection.candidates",
                        &token,
                        binary,
                        // A saved CLI grant only retains a verified LAN endpoint.
                        json!({"automaticWan":false}),
                        10,
                    );
                    if let Ok(Ok(data)) =
                        timeout(Duration::from_secs(10), request(&route, &query)).await
                    {
                        let status = wire::Request::new("status", &token, binary, json!({}), 5);
                        if let Ok(Some(best)) = route.prefer_persistent_lan(&data, &status).await {
                            direct = best;
                        }
                    }
                }
                route.require().await?;
                let saved = Saved {
                    host: if relay { &peer.support_id } else { &peer.host },
                    port: if relay { 443 } else { peer.port },
                    fingerprint: &peer.fingerprint,
                    token: &token,
                    relay_url: &profile.relay_url,
                    direct_host: if relay { &direct.0 } else { "" },
                    direct_port: if relay { direct.1 } else { 0 },
                    platform: if android { "android" } else { "" },
                    wan_endpoint: wan,
                    native_lease: "",
                    native_owner: "",
                };
                let bytes = Zeroizing::new(serde_json::to_vec(&saved)?);
                if check() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                enrollment::save_pair(path, &bytes)
            };
            tokio::select! {
                biased;
                _ = cancelled(check) => Err(io::ErrorKind::Interrupted.into()),
                result = run => result,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_standalone_grant_can_resume_a_private_pairing() {
        let id = "11".repeat(32);
        let mut peer = Peer {
            fingerprint: id.clone(),
            support_id: "RD-1234-5678-9876-1234".into(),
            platform: "android".into(),
            ..Default::default()
        };
        let raw = serde_json::to_vec(
            &json!({"host":peer.support_id, "port":443, "fingerprint":id, "token":"A1".repeat(32)}),
        )
        .unwrap();
        let mut saved = Saved::parse(&raw).unwrap();
        assert!(resumable(&saved, &peer));
        saved.native_lease = "12345678901234567890123456789012";
        assert!(!resumable(&saved, &peer));
        saved.native_lease = "";
        peer.support_id = "RD-1234-5678-9876-1235".into();
        assert!(!resumable(&saved, &peer));
        peer.platform = "windows".into();
        assert!(resumable(&saved, &peer));
        peer.fingerprint = "BB".repeat(32);
        assert!(!resumable(&saved, &peer));
        peer.fingerprint = id;
        peer.support_id.clear();
        assert!(!resumable(&saved, &peer));
    }
}
