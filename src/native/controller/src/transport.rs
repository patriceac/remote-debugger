//! Direct-first viewer transport. The roster identity, current controller and
//! private access are rechecked on every path including direct LAN connections.
use super::{
    Peer, denied, digest,
    discovery::{interfaces, lan_address, unicast, wan},
    enrollment::binary,
    invalid, is_hex,
    relay::{Network, expired},
    wire,
};
use p256::{SecretKey, pkcs8::EncodePrivateKey};
use rcgen::{
    CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256,
};
use serde_json::{Value, json};
use std::{
    io,
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::Mutex,
    time::{Instant, sleep, timeout},
};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{
        self, CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        crypto::{self, WebPkiSupportedAlgorithms},
        pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    },
};

mod candidates;

pub(super) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}
pub(super) type Channel = TlsStream<Box<dyn Duplex>>;

// RD publishes a SHA-256 pin for its own certificate, not a public CA-issued
// web identity. Verify the pinned leaf and let rustls verify CertificateVerify.
#[derive(Debug)]
struct Pin {
    fingerprint: String,
    algorithms: WebPkiSupportedAlgorithms,
}
impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if digest(leaf.as_ref()) != self.fingerprint {
            return Err(rustls::Error::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

// Match the existing Schannel endpoint's TLS 1.2/1.3 suite profile. rustls
// deprecates this provider for users who require hybrid post-quantum suites.
#[allow(deprecated)]
pub fn provider() -> crypto::CryptoProvider {
    crypto::ring::default_provider()
}

fn pinned_peer(fingerprint: &str) -> io::Result<Arc<Pin>> {
    if !is_hex(fingerprint, 64) {
        return Err(denied());
    }
    Ok(Arc::new(Pin {
        fingerprint: fingerprint.to_ascii_uppercase(),
        algorithms: provider().signature_verification_algorithms,
    }))
}

pub(super) fn client_config(key: SecretKey, fingerprint: &str) -> io::Result<ClientConfig> {
    tls_config(key, pinned_peer(fingerprint)?)
}

/// Read a one-time TLS self-test challenge on an already-connected loopback
/// socket. The installer cannot issue a command or establish a support grant.
pub async fn receive_local_probe(socket: TcpStream, fingerprint: &str) -> io::Result<[u8; 16]> {
    use tokio::io::AsyncReadExt;
    if !socket.local_addr()?.ip().is_loopback() || !socket.peer_addr()?.ip().is_loopback() {
        return Err(denied());
    }
    let config = ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(pinned_peer(fingerprint)?)
        .with_no_client_auth();
    let name = ServerName::try_from("RemoteDebugger").map_err(|_| denied())?;
    let mut tls = TlsConnector::from(Arc::new(config))
        .connect(name, socket)
        .await?;
    let mut challenge = [0; 16];
    tls.read_exact(&mut challenge).await?;
    Ok(challenge)
}

pub(super) fn tls_config(
    key: SecretKey,
    verifier: Arc<dyn ServerCertVerifier>,
) -> io::Result<ClientConfig> {
    let der = key.to_pkcs8_der().map_err(|_| denied())?;
    let private = PrivatePkcs8KeyDer::from(der.as_bytes());
    let certificate = controller_certificate(&private)?;
    let builder = ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?;
    builder
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![certificate], private.clone_key().into())
        .map_err(io::Error::other)
}

pub fn controller_certificate(
    private: &PrivatePkcs8KeyDer<'_>,
) -> io::Result<CertificateDer<'static>> {
    let keys = KeyPair::from_pkcs8_der_and_sign_algo(private, &PKCS_ECDSA_P256_SHA256)
        .map_err(|_| denied())?;
    let mut params = CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "RemoteDebugger Controller");
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let now = OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::minutes(5);
    params.not_after = now + time::Duration::hours(1);
    let certificate = params.self_signed(&keys).map_err(|_| denied())?;
    Ok(certificate.into())
}

enum Source {
    Roster,
    LanSelection,
    Saved(Option<super::discovery::Endpoint>),
}

pub(super) struct Route {
    source: Source,
    pub network: Arc<Network>,
    pub peer: Peer,
    pub row: Option<usize>,
    verified: Mutex<Option<Instant>>,
    revoked: AtomicBool,
    cooldown: std::sync::Mutex<RouteCooldown>,
    pub(super) failures: Option<std::sync::mpsc::SyncSender<(&'static str, io::ErrorKind)>>,
}

#[derive(Default)]
struct RouteCooldown {
    network: Vec<(Ipv4Addr, u8)>,
    generation: u64,
    failed: std::collections::HashMap<(String, u16), Instant>,
    nearby: Option<(String, u16)>,
    temporary: Option<(String, u16)>,
    next_advertised: Option<Instant>,
    next_probe: Option<Instant>,
    changed: bool,
}

impl RouteCooldown {
    fn refresh(&mut self, mut network: Vec<(Ipv4Addr, u8)>, now: Instant) {
        network.sort_unstable();
        if self.network != network {
            self.network = network;
            self.generation = self.generation.wrapping_add(1);
            self.failed.clear();
            self.nearby = None;
            self.temporary = None;
            self.next_advertised = None;
            self.changed = self.next_probe.is_some();
        } else {
            self.failed.retain(|_, until| *until > now);
        }
        self.next_probe.get_or_insert(now + Duration::from_secs(60));
    }

    fn probe_due(&mut self, now: Instant, using_lan: bool) -> bool {
        if !self.changed && self.next_probe.is_some_and(|due| due > now) {
            return false;
        }
        self.next_probe = Some(now + Duration::from_secs(60));
        std::mem::take(&mut self.changed)
            || (!using_lan
                && self
                    .nearby
                    .as_ref()
                    .is_none_or(|key| self.failed.contains_key(key)))
    }

    fn fail(&mut self, generation: u64, endpoint: (String, u16), now: Instant) {
        // A socket opened on the previous network may time out after the reset.
        if generation == self.generation {
            self.failed.insert(endpoint, now + Duration::from_secs(120));
        }
    }

    fn direct_attempts(
        &mut self,
        peer: &Peer,
        saved: Option<super::discovery::Endpoint>,
        near: impl Fn(&str) -> bool,
        fallback: bool,
        root: &std::path::Path,
    ) -> Vec<(String, u16)> {
        let mut attempts = Vec::with_capacity(5);
        let mut add = |key| {
            if !attempts.contains(&key) {
                attempts.push(key);
            }
        };
        let nearby = self.nearby.as_ref().map(|(h, p)| (h, *p));
        for (host, port) in nearby.into_iter().chain([
            (&peer.host, peer.port),
            (&peer.direct_host, peer.direct_port),
        ]) {
            if port != 0 && near(host) {
                add((host.clone(), port));
            }
        }
        if let Some(address) = saved {
            add((address.host, address.port));
        }
        // Exclusive checks still try configured addresses that are cooling
        // down, and never use a temporary offer or a relay.
        if fallback {
            if let Some(address) = self.temporary_wan(root) {
                add(address.clone());
            }
            attempts.retain(|key| !self.failed.contains_key(key));
        }
        attempts
    }
}

impl super::Controller {
    /// Subscribe on the worker clone before pairing. Even a failed pairing
    /// should report the failed routes, without endpoints or error text.
    pub fn observe_route_failures(
        &mut self,
    ) -> std::sync::mpsc::Receiver<(&'static str, io::ErrorKind)> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(32);
        self.failures = Some(sender);
        receiver
    }
}

fn report_failure(
    sender: &std::sync::mpsc::SyncSender<(&'static str, io::ErrorKind)>,
    label: &'static str,
    kind: io::ErrorKind,
) {
    if kind != io::ErrorKind::Interrupted {
        let _ = sender.try_send((label, kind));
    }
}

// A selected loopback address is local, but cannot be a discovery candidate.
fn direct_label(host: &str, adapters: &[if_addrs::Ifv4Addr]) -> &'static str {
    if host
        .parse::<Ipv4Addr>()
        .is_ok_and(|ip| ip.is_loopback() || lan_address(ip, adapters))
    {
        "Direct LAN"
    } else {
        "Direct WAN"
    }
}

impl Route {
    /// Only the visible stream owner can start an active-session lookup.
    /// Save a candidate for the next socket. Never move an open connection.
    pub fn should_probe_lan(&self, using_lan: bool) -> bool {
        let Ok(adapters) = interfaces() else {
            return false;
        };
        let Ok(mut state) = self.cooldown.lock() else {
            return false;
        };
        let now = Instant::now();
        state.refresh(adapters.iter().map(|a| (a.ip, a.prefixlen)).collect(), now);
        state.probe_due(now, using_lan)
    }

    pub fn note_lan(&self, endpoint: (String, u16)) {
        if let Ok(mut state) = self.cooldown.lock()
            && !state.changed
        {
            state.nearby = Some(endpoint);
        }
    }

    pub fn new(network: Arc<Network>, peer: Peer) -> Self {
        Self {
            source: Source::Roster,
            network,
            peer,
            row: None,
            verified: Mutex::new(None),
            revoked: AtomicBool::new(false),
            cooldown: Default::default(),
            failures: None,
        }
    }
    /// CLI routes use the explicitly selected host or the encrypted grant's
    /// fallback. A different WAN address from the GUI must never replace it.
    pub fn from_saved(
        network: Arc<Network>,
        peer: Peer,
        wan: Option<super::discovery::Endpoint>,
    ) -> io::Result<Self> {
        if !is_hex(&peer.fingerprint, 64) {
            return Err(denied());
        }
        if peer.support_id.is_empty() {
            super::preferences::host(&peer.host)?;
            if peer.port == 0 {
                return Err(denied());
            }
        } else {
            if network.profile.lan_only() {
                return Err(denied());
            }
            super::discovery::session_id(&peer.support_id)?;
            if let Some(address) = &wan {
                super::preferences::host(&address.host)?;
                if address.port == 0 {
                    return Err(denied());
                }
            }
        }
        let mut route = Self::new(network, peer);
        route.source = Source::Saved(wan);
        Ok(route)
    }

    pub fn from_lan_selection(network: Arc<Network>, peer: Peer) -> io::Result<Self> {
        if !network.profile.lan_only()
            || !peer.support_id.is_empty()
            || peer.port == 0
            || !is_hex(&peer.fingerprint, 64)
            || !peer.online
        {
            return Err(denied());
        }
        let mut route = Self::new(network, peer);
        route.source = Source::LanSelection;
        Ok(route)
    }

    pub async fn require(&self) -> io::Result<()> {
        self.network.check()?;
        if !matches!(self.source, Source::Roster) && self.network.profile.lan_only() {
            return Ok(());
        }
        let mut verified = self.verified.lock().await;
        if self.revoked.load(Ordering::Acquire) {
            return Err(denied());
        }
        if verified.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            return Ok(());
        }
        if let Err(e) = self.network.access(&self.peer.fingerprint).await {
            if let Some(i) = self.row {
                discovery_log!("row={} membership error {:?}", i, e.kind());
            }
            if e.kind() == io::ErrorKind::PermissionDenied {
                self.revoked.store(true, Ordering::Release);
            }
            return Err(e);
        }
        *verified = Some(Instant::now());
        Ok(())
    }

    pub async fn watch(&self) -> io::Error {
        self.watch_with(|| Ok(())).await
    }

    pub(super) async fn watch_with(&self, selected: impl Fn() -> io::Result<()>) -> io::Error {
        loop {
            sleep(Duration::from_millis(500)).await;
            if let Err(e) = selected() {
                return e;
            }
            if let Err(e) = self.require().await {
                return e;
            }
        }
    }

    async fn handshake(&self, socket: Box<dyn Duplex>) -> io::Result<Channel> {
        let config = client_config(self.network.profile.key()?, &self.peer.fingerprint)?;
        let name =
            ServerName::try_from("RemoteDebugger").map_err(|_| invalid("Invalid RD TLS name."))?;
        let tls = TlsConnector::from(Arc::new(config))
            .connect(name, socket)
            .await?;
        self.require().await?;
        Ok(tls)
    }

    async fn tcp(
        &self,
        host: &str,
        port: u16,
        adapters: &[if_addrs::Ifv4Addr],
    ) -> io::Result<Channel> {
        let addresses = tokio::net::lookup_host((host, port))
            .await?
            .filter(|a| matches!(a.ip(), std::net::IpAddr::V4(ip) if unicast(ip, adapters)))
            .collect::<Vec<_>>();
        let socket = TcpStream::connect(&addresses[..]).await?;
        socket.set_nodelay(true)?;
        self.handshake(Box::new(socket)).await
    }

    pub async fn open(&self, direct_only: bool) -> io::Result<(Channel, &'static str)> {
        self.require().await?;
        let peer = &self.peer;
        let adapters = interfaces().unwrap_or_default();
        let near = |host: &str| {
            host.parse::<Ipv4Addr>()
                .is_ok_and(|ip| lan_address(ip, &adapters))
        };
        if matches!(self.source, Source::Saved(_)) && peer.support_id.is_empty() {
            let label = direct_label(&peer.host, &adapters);
            return Ok((self.tcp(&peer.host, peer.port, &adapters).await?, label));
        }
        if matches!(self.source, Source::LanSelection) {
            if !near(&peer.host) {
                return Err(denied());
            }
            return Ok((
                self.tcp(&peer.host, peer.port, &adapters).await?,
                "Direct LAN",
            ));
        }
        let fallback_address = match &self.source {
            Source::Saved(address) => address.clone(),
            _ => wan(&self.network.profile.root, &peer.fingerprint),
        };
        let fallback = !direct_only && !peer.support_id.is_empty();
        let (generation, candidates) = {
            let mut cooldown = self.cooldown.lock().map_err(|_| denied())?;
            cooldown.refresh(
                adapters.iter().map(|a| (a.ip, a.prefixlen)).collect(),
                Instant::now(),
            );
            let candidates = cooldown.direct_attempts(
                peer,
                fallback_address,
                near,
                fallback,
                &self.network.profile.root,
            );
            (cooldown.generation, candidates)
        };
        let mut last = None;
        for (host, port) in candidates {
            let label = direct_label(&host, &adapters);
            match timeout(Duration::from_secs(2), self.tcp(&host, port, &adapters))
                .await
                .map_err(expired)
                .and_then(|r| r)
                .inspect_err(|error| {
                    if fallback && let Some(sender) = &self.failures {
                        report_failure(sender, label, error.kind());
                    }
                }) {
                Ok(tls) => {
                    if let Some(i) = self.row {
                        discovery_log!("row={} {} pinned", i, label);
                    }
                    return Ok((tls, label));
                }
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(e),
                Err(e) => {
                    if let Some(i) = self.row {
                        discovery_log!("row={} {} failed {:?}", i, label, e.kind());
                    }
                    if fallback {
                        self.cooldown.lock().map_err(|_| denied())?.fail(
                            generation,
                            (host, port),
                            Instant::now(),
                        );
                    }
                    last = Some(e);
                }
            }
        }
        if !fallback {
            return Err(last.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::NotConnected, "The device is offline.")
            }));
        }
        let channel = timeout(Duration::from_secs(15), async {
            let raw = self.network.websocket(&peer.support_id).await?;
            self.handshake(Box::new(raw)).await
        })
        .await
        .map_err(expired)??;
        Ok((channel, "Relay"))
    }

    /// Ask an enrolled receiver to consult its own signed feed. No URL,
    /// installer or version is accepted from the controller.
    async fn request_check(&self, updater: &str) -> io::Result<()> {
        let (mut client, _) = self.open(false).await?;
        let binary = binary()?;
        let request =
            wire::Request::new("admin.checkNow", "", binary, json!({"checkProof":true}), 30);
        wire::send(&mut client, &request).await?;
        let challenge = wire::reply(&mut client, &request.id).await?;
        let target = &self.peer.fingerprint;
        let profile = &self.network.profile;
        let nonce = challenge["nonce"].as_str().ok_or_else(denied)?;
        let ticket = self.network.ticket(Some(target)).await?;
        self.require().await?;
        let authorization = profile.sign(nonce, target, "admin.checkNow", binary)?;
        wire::send(
            &mut client,
            &json!({"authorization":authorization,"ticket":&*ticket}),
        )
        .await?;
        let mut reply = wire::reply(&mut client, &request.id).await?;
        if let Some(nonce) = reply.get("checkNonce") {
            self.require().await?;
            let proof = profile.sign(
                nonce.as_str().ok_or_else(denied)?,
                updater,
                "updater.checkNow",
                binary,
            )?;
            wire::send(&mut client, &proof).await?;
            reply = wire::reply(&mut client, &request.id).await?;
        }
        if reply["requested"] != true {
            return Err(denied());
        }
        Ok(())
    }

    pub async fn inspect(&self, direct_only: bool) -> io::Result<Value> {
        let (mut client, _) = self.open(direct_only).await?;
        if let Some(i) = self.row {
            discovery_log!("row={} request inspection", i);
        }
        let binary = binary()?;
        let request =
            wire::Request::new("admin.inspect", "", binary, json!({"versionOnly":true}), 30);
        wire::send(&mut client, &request).await?;
        let challenge = wire::reply(&mut client, &request.id).await?;
        if let Some(i) = self.row {
            discovery_log!("row={} inspection challenge received", i);
        }
        let nonce = challenge["nonce"].as_str().ok_or_else(denied)?;
        let authorization =
            self.network
                .profile
                .sign(nonce, &self.peer.fingerprint, "admin.inspect", binary)?;
        let ticket = self.network.ticket(Some(&self.peer.fingerprint)).await?;
        wire::send(
            &mut client,
            &json!({"authorization":authorization,"ticket":&*ticket}),
        )
        .await?;
        let reply = wire::reply(&mut client, &request.id).await?;
        if reply["fingerprint"] != self.peer.fingerprint {
            return Err(denied());
        }
        Ok(reply)
    }
}

impl crate::Controller {
    pub fn request_update_check(&self, peer: &Peer, updater: &str) -> io::Result<()> {
        if self.lan_only()
            || peer.platform != "windows"
            || !peer.independent_updater
            || !peer.online
            || !is_hex(&peer.fingerprint, 64)
            || !is_hex(updater, 64)
            || !self.may_manage(peer)
        {
            return Err(denied());
        }
        self.check_role()?;
        let route = Route::new(self.network.clone(), peer.clone());
        self.runtime.block_on(async {
            timeout(Duration::from_secs(30), async {
                let reports = super::discovery::reports(&self.network).await?;
                if !reports.as_array().is_some_and(|rows| {
                    rows.iter()
                        .any(|r| r["fingerprint"] == peer.fingerprint && r["updater"] == updater)
                }) {
                    return Err(denied());
                }
                route.request_check(updater).await
            })
            .await
            .map_err(expired)?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_observations_survive_failed_pairing_and_skip_cancellation() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        report_failure(&sender, "Direct LAN", io::ErrorKind::Interrupted);
        report_failure(&sender, "Direct WAN", io::ErrorKind::ConnectionRefused);
        report_failure(&sender, "Direct LAN", io::ErrorKind::TimedOut);
        drop(sender);
        assert_eq!(
            receiver.try_iter().collect::<Vec<_>>(),
            [("Direct WAN", io::ErrorKind::ConnectionRefused)]
        );
    }

    #[test]
    fn direct_priority_and_exclusive_checks_match_the_trial() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let lan = ("192.168.1.2".to_string(), 45832);
        let saved = ("saved.example".to_string(), 443);
        let temporary = ("203.0.113.1".to_string(), 50842);
        let peer = Peer {
            host: lan.0.clone(),
            port: lan.1,
            ..Default::default()
        };
        let mut state = RouteCooldown {
            nearby: Some(lan.clone()),
            temporary: Some(temporary.clone()),
            ..Default::default()
        };
        let plan = |state: &mut RouteCooldown, fallback| {
            state.direct_attempts(
                &peer,
                Some(crate::discovery::Endpoint {
                    host: saved.0.clone(),
                    port: saved.1,
                }),
                |host| host == lan.0,
                fallback,
                &root,
            )
        };
        assert_eq!(
            plan(&mut state, true),
            [lan.clone(), saved.clone(), temporary.clone()]
        );
        state.fail(state.generation, lan.clone(), Instant::now());
        assert_eq!(plan(&mut state, true), [saved.clone(), temporary]);
        assert_eq!(plan(&mut state, false), [lan.clone(), saved.clone()]);
        state.temporary = Some(saved.clone());
        assert_eq!(plan(&mut state, true), [saved]);
    }

    #[test]
    fn selected_loopback_is_local_but_excluded_from_discovery() {
        assert_eq!(direct_label("127.0.0.1", &[]), "Direct LAN");
        assert!(!lan_address(Ipv4Addr::LOCALHOST, &[]));
        assert_eq!(direct_label("example.test", &[]), "Direct WAN");
    }

    #[test]
    fn direct_failures_expire_per_endpoint_or_on_a_network_change() {
        let now = Instant::now();
        let lan = vec![(Ipv4Addr::new(192, 0, 2, 2), 24)];
        let mut state = RouteCooldown::default();
        state.refresh(lan.clone(), now);
        assert!(state.advertised_due(now));
        assert!(!state.advertised_due(now + Duration::from_secs(59)));
        assert!(state.advertised_due(now + Duration::from_secs(60)));
        assert!(!state.probe_due(now + Duration::from_secs(59), false));
        assert!(state.probe_due(now + Duration::from_secs(60), false));
        assert!(!state.probe_due(now + Duration::from_secs(120), true));
        state.nearby = Some(("192.0.2.3".into(), 45832));
        state.temporary = Some(("8.8.8.8".into(), 50842));
        let original = state.generation;
        state.fail(original, ("peer.example.test".into(), 45832), now);
        state.refresh(lan.clone(), now + Duration::from_secs(119));
        assert!(
            state
                .failed
                .contains_key(&("peer.example.test".into(), 45832))
        );
        assert!(
            !state
                .failed
                .contains_key(&("peer.example.test".into(), 45833))
        );
        state.refresh(lan, now + Duration::from_secs(120));
        assert!(state.failed.is_empty());
        state.fail(original, ("peer.example.test".into(), 45832), now);
        state.refresh(vec![(Ipv4Addr::new(192, 0, 2, 4), 24)], now);
        state.fail(original, ("peer.example.test".into(), 45832), now);
        assert!(state.failed.is_empty());
        assert!(state.nearby.is_none());
        assert!(state.temporary.is_none());
        assert!(state.advertised_due(now));
        assert!(state.probe_due(now, true));
        assert!(!state.probe_due(now, false));
    }
    use base64::{Engine, engine::general_purpose::STANDARD};
    use p256::pkcs8::EncodePublicKey;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn unrecognized_certificate_is_never_accepted() {
        let verifier = Pin {
            fingerprint: "A".repeat(64),
            algorithms: provider().signature_verification_algorithms,
        };
        assert!(
            verifier
                .verify_server_cert(
                    &CertificateDer::from(&[0x01, 0x02][..]),
                    &[],
                    &ServerName::try_from("RemoteDebugger").unwrap(),
                    &[],
                    UnixTime::now()
                )
                .is_err()
        );
    }

    #[tokio::test]
    #[ignore = "requires PowerShell 7 and Windows Schannel"]
    async fn windows_mutual_tls() {
        timeout(Duration::from_secs(30), async {
            let key = SecretKey::from_slice(&rand::random::<[u8; 32]>()).unwrap();
            let expected =
                STANDARD.encode(key.public_key().to_public_key_der().unwrap().as_bytes());
            let mut child = tokio::process::Command::new("pwsh")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-File",
                    concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../../../tests/interop/tls-peer.ps1"
                    ),
                    "-Expected",
                    &expected,
                ])
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let handshake = BufReader::new(child.stdout.take().unwrap())
                .lines()
                .next_line()
                .await
                .unwrap()
                .unwrap();
            let (port, pin) = handshake.split_once(' ').unwrap();
            let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, port.parse::<u16>().unwrap()))
                .await
                .unwrap();
            let config = client_config(key, pin).unwrap();
            let mut tls = TlsConnector::from(Arc::new(config))
                .connect(ServerName::try_from("RemoteDebugger").unwrap(), tcp)
                .await
                .unwrap();
            tls.write_u8(42).await.unwrap();
            tls.flush().await.unwrap();
            assert_eq!(tls.read_u8().await.unwrap(), 43);
            assert!(child.wait().await.unwrap().success());
        })
        .await
        .unwrap()
    }
}
