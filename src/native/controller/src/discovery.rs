//! Device identity comes from the authenticated roster. Discovery contributes
//! only endpoint information. Last-known routes cannot authorize a session.
use super::transport::Route;
use super::{
    denied, digest,
    enrollment::{self, binary},
    invalid, is_hex,
    relay::Network,
};
use futures_util::{StreamExt, stream};
use if_addrs::{IfAddr, Ifv4Addr};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    net::UdpSocket,
    time::{Instant, timeout, timeout_at},
};

pub(super) const QUERY: &[u8] = b"REMOTEDEBUGGER_DISCOVER_V2";
const DISCOVERY_PORT: u16 = 45833;
const DEADLINE: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default)]
pub struct Peer {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
    pub support_id: String,
    pub platform: String,
    pub version: String,
    pub state: String,
    pub detail: String,
    pub route: String,
    pub direct_host: String,
    pub direct_port: u16,
    pub last_seen_utc: String,
    pub last_connection_utc: String,
    pub online: bool,
    pub percent: u8,
    pub signed_in_user: String,
    pub sign_in_ready: bool,
    pub independent_updater: bool,
    pub suggested_wake_mac: String,
    pub hidden_service: bool,
    pub sha256: String,
}

pub(super) fn session_id(text: &str) -> io::Result<String> {
    let value = text.trim().replace('-', "").to_ascii_uppercase();
    let value = value.strip_prefix("RD").unwrap_or(&value);
    if !is_hex(value, 16) {
        return Err(invalid("Invalid support ID."));
    }
    Ok(value.into())
}

pub fn display_id(value: &str) -> io::Result<String> {
    let id = session_id(value)?;
    Ok(format!(
        "RD-{}-{}-{}-{}",
        &id[0..4],
        &id[4..8],
        &id[8..12],
        &id[12..16]
    ))
}

fn name(raw: &str) -> Option<String> {
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
    {
        return None;
    }
    let mut value = raw.trim();
    while let Some(label) = value.strip_suffix(" (Android)") {
        value = label.trim_end();
    }
    (1..=128)
        .contains(&value.encode_utf16().count())
        .then(|| value.to_owned())
}

pub(super) fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .expect("current time in RFC3339 range")
}

fn string(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or("").into()
}

fn parse_peer(peer: &Value) -> Option<Peer> {
    let fingerprint = peer["fingerprint"].as_str()?.to_ascii_uppercase();
    let raw_name = peer["name"].as_str()?;
    let name = name(raw_name)?;
    if !is_hex(&fingerprint, 64) {
        return None;
    }
    let host = string(peer, "host");
    let port = peer["port"].as_u64().unwrap_or_default().try_into().ok()?;
    let platform = match peer["platform"].as_str().unwrap_or("") {
        "android" => "android",
        "" if raw_name.ends_with(" (Android)") => "android",
        "" | "windows" => "windows",
        _ => return None,
    };
    let support_id = match peer["supportId"].as_str().unwrap_or("") {
        "" => String::new(),
        id => display_id(id).ok()?,
    };
    Some(Peer {
        name,
        host,
        port,
        fingerprint,
        support_id,
        platform: platform.into(),
        state: "offline".into(),
        ..Peer::default()
    })
}

fn cache_data(root: &Path) -> io::Result<Vec<Value>> {
    match enrollment::read(&root.join("devices.dpapi")) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn from_cache(data: &[Value], local: &str) -> Vec<Peer> {
    let mut seen = HashSet::from([local.to_ascii_uppercase()]);
    for record in data.iter().filter(|v| v["removed"] == true) {
        seen.insert(string(&record["peer"], "fingerprint").to_ascii_uppercase());
    }
    data.iter()
        .filter_map(|row| {
            let mut peer = parse_peer(&row["peer"])?;
            if !seen.insert(peer.fingerprint.clone()) {
                return None;
            }
            peer.version = string(row, "version");
            peer.sha256 = string(row, "sha256");
            peer.last_seen_utc = string(row, "lastSeenUtc");
            peer.last_connection_utc = string(row, "lastConnectionUtc");
            peer.route = string(row, "lastRoute");
            peer.independent_updater = row["independentUpdater"] == true;
            peer.direct_host = string(&row["directAddress"], "host");
            peer.direct_port = row["directAddress"]["port"]
                .as_u64()
                .unwrap_or_default()
                .try_into()
                .unwrap_or_default();
            if peer.direct_host.is_empty() && peer.host.parse::<Ipv4Addr>().is_ok() {
                peer.direct_host.clone_from(&peer.host);
                peer.direct_port = peer.port;
            }
            Some(peer)
        })
        .collect()
}

pub(super) fn cached(network: &Network) -> io::Result<Vec<Peer>> {
    network.check()?;
    let profile = &network.profile;
    if profile.lan_only() {
        return Ok(Vec::new());
    }
    Ok(from_cache(
        &cache_data(&profile.root)?,
        profile.fingerprint(),
    ))
}

fn edit_cache(network: &Network, apply: impl FnOnce(&mut Vec<Value>) -> bool) -> io::Result<()> {
    static STORE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = STORE.lock().map_err(|_| denied())?;
    network.check()?;
    let profile = &network.profile;
    let mut saved = cache_data(&profile.root)?;
    if !apply(&mut saved) {
        return Ok(());
    }
    enrollment::save(
        &profile.root,
        "devices.dpapi",
        &mut serde_json::to_vec(&saved)?,
    )
}

// Cache display history from a complete, current roster only. Cached rows
// always load offline. Never copy a discovery address or invitation into the
// connection history, and never let a late scan replace a newer session.
fn remember_display(saved: &mut Vec<Value>, peers: &[Peer]) -> bool {
    let mut dirty = false;
    for peer in peers {
        let matches = |row: &Value| matches_device(row, &peer.fingerprint);
        if saved
            .iter()
            .any(|row| matches(row) && row["removed"] == true)
        {
            continue;
        }
        let row = if let Some(i) = saved.iter().position(matches) {
            &mut saved[i]
        } else {
            saved.push(json!({"peer":{"fingerprint":peer.fingerprint, "host":"", "port":0}, "state":"offline"}));
            saved.last_mut().unwrap()
        };
        if row["peer"]["name"] != peer.name || row["peer"]["platform"] != peer.platform {
            row["peer"]["name"] = json!(peer.name);
            row["peer"]["platform"] = json!(peer.platform);
            dirty = true;
        }
        let timestamp = |s: &str| OffsetDateTime::parse(s, &Rfc3339).ok();
        if peer.online
            && timestamp(&peer.last_seen_utc) > row["lastSeenUtc"].as_str().and_then(timestamp)
        {
            row["lastSeenUtc"] = json!(peer.last_seen_utc);
            if peer.platform == "windows"
                && peer.state != "unknown"
                && release(&peer.version).is_some()
                && is_hex(&peer.sha256, 64)
            {
                row["version"] = json!(peer.version);
                row["sha256"] = json!(peer.sha256);
                row["independentUpdater"] = json!(peer.independent_updater);
            }
            dirty = true;
        }
    }
    dirty
}

fn matches_device(row: &Value, id: &str) -> bool {
    row["peer"]["fingerprint"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(id))
}

pub(super) fn contact(
    network: &Network,
    peer: &Peer,
    route: &str,
    started: &str,
    first: bool,
) -> io::Result<()> {
    edit_cache(network, |saved| {
        network.approved.read().is_ok_and(|approved| {
            approved.get(&peer.fingerprint) == Some(&peer.platform)
                && note_contact(saved, peer, route, started, first)
        })
    })
}

fn note_contact(
    saved: &mut Vec<Value>,
    peer: &Peer,
    route: &str,
    started: &str,
    first: bool,
) -> bool {
    if saved
        .iter()
        .any(|r| r["removed"] == true && matches_device(r, &peer.fingerprint))
    {
        return false;
    }
    let value = match saved
        .iter_mut()
        .find(|r| matches_device(r, &peer.fingerprint))
    {
        // A late stream or session-end callback cannot revive a removed PC
        // or rewrite another session's newer entry.
        Some(value) if !first => {
            if value["lastConnectionUtc"] != started {
                return false;
            }
            value["lastSeenUtc"] = json!(now());
            if !route.is_empty() {
                value["lastRoute"] = json!(route);
            }
            return true;
        }
        None if !first => return false,
        Some(value) => value,
        None => {
            saved.push(json!({"peer":{"fingerprint":peer.fingerprint},
                "version":peer.version,"sha256":peer.sha256,
                "independentUpdater":peer.independent_updater,
                "state":if peer.platform == "android" {"phone"} else {"current"}}));
            saved.last_mut().unwrap()
        }
    };
    // Keep extensions (including nested properties) from newer desktop builds.
    let identity = &mut value["peer"];
    identity["name"] = json!(peer.name);
    identity["host"] = json!(peer.host);
    identity["port"] = json!(peer.port);
    identity["platform"] = json!(peer.platform);
    identity["supportId"] = json!(peer.support_id);
    if !peer.direct_host.is_empty()
        && peer.direct_port != 0
        && (value["directAddress"].is_object() || value["directAddress"].is_null())
    {
        value["directAddress"]["host"] = json!(peer.direct_host);
        value["directAddress"]["port"] = json!(peer.direct_port);
    }
    value["lastConnectionUtc"] = json!(started);
    value["lastSeenUtc"] = json!(started);
    if !route.is_empty() {
        value["lastRoute"] = json!(route);
    }
    value["online"] = json!(true);
    true
}

/// Validate the entire authenticated roster before exposing any of its rows.
pub fn roster(reply: &Value, local: &str) -> io::Result<Vec<Peer>> {
    let rows = reply["devices"]
        .as_array()
        .filter(|v| v.len() <= 128)
        .ok_or_else(|| invalid("Invalid device roster."))?;
    let mut seen = HashSet::new();
    let mut peers = Vec::new();
    for row in rows {
        if !matches!(row["platform"].as_str(), Some("android") | Some("windows")) {
            return Err(invalid("Invalid device type."));
        }
        let peer = parse_peer(&json!({"platform":row["platform"],"fingerprint":row["fingerprint"],"name":row["name"]}))
            .ok_or_else(||invalid("Invalid device identity."))?;
        if !seen.insert(peer.fingerprint.clone()) {
            return Err(invalid("Duplicate device in roster."));
        }
        if peer.fingerprint != local {
            peers.push(peer);
        }
    }
    Ok(peers)
}

fn reconcile(saved: Vec<Peer>, members: Vec<Peer>) -> Vec<Peer> {
    let mut lookup: HashMap<_, _> = saved
        .into_iter()
        .map(|p| (p.fingerprint.clone(), p))
        .collect();
    members
        .into_iter()
        .map(|member| {
            if let Some(mut found) = lookup.remove(&member.fingerprint) {
                found.name = member.name;
                found.platform = member.platform;
                found
            } else {
                member
            }
        })
        .collect()
}

fn accept_members(network: &Network, revision: u64, members: &[Peer]) -> io::Result<()> {
    let mut approved = network.approved.write().map_err(|_| denied())?;
    // A canceled/late UI scan must not overwrite a newer CLI or pairing scan.
    if revision != network.roster_revision.load(Ordering::Acquire) {
        return Ok(());
    }
    *approved = members
        .iter()
        .map(|p| (p.fingerprint.clone(), p.platform.clone()))
        .collect();
    Ok(())
}

fn confirmed_removal(reply: &Value, local: &str, target: &str) -> io::Result<Vec<Peer>> {
    let members = roster(reply, local)?;
    if members
        .iter()
        .any(|p| p.fingerprint.eq_ignore_ascii_case(target))
    {
        return Err(invalid("The device is still paired."));
    }
    Ok(members)
}

fn forget_contact(rows: &mut Vec<Value>, id: &str) -> bool {
    let before = rows.len();
    rows.retain(|row| !matches_device(row, id));
    rows.len() != before
}

pub struct RosterChange {
    pub devices: Vec<Peer>,
    /// The relay can confirm removal even when a local cache is unavailable.
    pub cache: io::Result<()>,
}

fn maintenance_name(reply: &Value, local: &str, target: &str) -> io::Result<String> {
    if !is_hex(local, 64) || local.eq_ignore_ascii_case(target) {
        return Err(denied());
    }
    roster(reply, local)?
        .into_iter()
        .find(|row| row.platform == "windows" && row.fingerprint == target)
        .map(|row| row.name)
        .ok_or_else(denied)
}

impl super::Controller {
    /// Fetch just the authenticated roster. A cached or LAN-only match is
    /// insufficient to open the installed maintenance dialog.
    pub fn maintenance_target(&self, peer: &Peer) -> io::Result<String> {
        let network = &self.network;
        let _guard = network
            .roster_gate
            .try_read()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        network.check()?;
        if network.profile.relay_url.trim_end_matches('/') != super::relay::WINDOWS_ORIGIN
            || peer.platform != "windows"
            || !self.may_manage(peer)
        {
            return Err(denied());
        }
        let reply = self.runtime.block_on(async {
            timeout(Duration::from_secs(5), network.roster())
                .await
                .map_err(super::relay::expired)?
        })?;
        network.check()?;
        maintenance_name(&reply, network.profile.fingerprint(), &peer.fingerprint)
    }

    /// Managed profiles only. Called exclusively after the local desktop's
    /// default-No unpair warning for this exact, still-selected identity.
    pub fn remove_confirmed(&self, peer: &Peer, displayed: Vec<Peer>) -> io::Result<RosterChange> {
        let network = &self.network;
        let _exclusive = network
            .roster_gate
            .try_write()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        network.check()?;
        if !self.may_manage(peer)
            || !displayed.iter().any(|p| {
                p.fingerprint == peer.fingerprint
                    && p.platform == peer.platform
                    && p.name == peer.name
            })
        {
            return Err(denied());
        }
        let id = &peer.fingerprint;
        let reply = self.runtime.block_on(async {
            timeout(DEADLINE, network.exchange_roster(Some(id)))
                .await
                .map_err(super::relay::expired)?
        })?;
        let members = confirmed_removal(&reply, network.profile.fingerprint(), id)?;
        network.check()?;
        accept_members(
            network,
            network.roster_revision.load(Ordering::Acquire),
            &members,
        )?;
        let cache = edit_cache(network, |rows| forget_contact(rows, id));
        Ok(RosterChange {
            devices: reconcile(displayed, members),
            cache,
        })
    }
}

pub(super) async fn reports(network: &Network) -> io::Result<Value> {
    network.check()?;
    let (members, mut reports) = tokio::try_join!(network.roster(), network.update_reports())?;
    let allowed: HashSet<_> = roster(&members, network.profile.fingerprint())?
        .into_iter()
        .filter(|p| p.platform == "windows")
        .map(|p| p.fingerprint)
        .collect();
    let rows = reports
        .as_array_mut()
        .ok_or_else(|| invalid("Invalid Windows update reports."))?;
    let mut seen = HashSet::new();
    rows.retain(|r| {
        r["fingerprint"]
            .as_str()
            .is_some_and(|s| allowed.contains(s) && seen.insert(s.to_owned()))
    });
    network.check()?;
    Ok(reports)
}

pub(super) fn interfaces() -> io::Result<Vec<Ifv4Addr>> {
    Ok(if_addrs::get_if_addrs()?
        .into_iter()
        .filter(|i| i.is_oper_up())
        .filter_map(|i| match i.addr {
            IfAddr::V4(v) => Some(v),
            _ => None,
        })
        .collect())
}

pub(super) fn unicast(ip: Ipv4Addr, list: &[Ifv4Addr]) -> bool {
    !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_broadcast()
        && !list.iter().any(|a| {
            a.broadcast == Some(ip) || (1..31).contains(&a.prefixlen) && (a.ip | !a.netmask) == ip
        })
}

pub(super) fn lan_address(ip: Ipv4Addr, list: &[Ifv4Addr]) -> bool {
    !ip.is_loopback()
        && unicast(ip, list)
        && !list.iter().any(|i| i.ip == ip)
        && list
            .iter()
            .any(|i| i.prefixlen > 0 && (ip & i.netmask) == (i.ip & i.netmask))
}

async fn local(
    network: &Network,
    window: Duration,
    peers: &mut Vec<Peer>,
    permitted: impl Fn() -> bool,
    destination: Option<Ipv4Addr>,
) -> io::Result<()> {
    if !permitted() {
        return Ok(());
    }
    let ticket = if network.profile.lan_only() {
        None
    } else {
        Some(network.ticket(None).await?)
    };
    probe(
        window,
        destination,
        permitted,
        |nonce| {
            let hash = binary()?;
            let proof = network
                .profile
                .sign(nonce, &digest(QUERY), "support.discover", hash)?;
            Ok(serde_json::to_vec(
                &json!({"nonce":nonce,"binary":hash,"proof":proof,"mobile":null,"discovery":ticket.as_deref()}),
            )?)
        },
        |row, address| {
            if let Some(mut peer) = parse_peer(row).filter(|p| p.port != 0) {
                peer.host = address.to_string();
                peers.push(peer);
            }
        },
    ).await
}

/// Run the same LAN exchange for an authorized host which may have no
/// private relay profile. All callbacks stay on the calling worker thread.
pub fn probe_lan(
    window: Duration,
    cancelled: impl Fn() -> bool,
    authorize: impl Fn(&str) -> io::Result<Vec<u8>>,
    accept: impl FnMut(&Value, Ipv4Addr),
) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    runtime.block_on(async {
        tokio::select! {
            result = probe(window, None, || !cancelled(), authorize, accept) => result,
            _ = async { while !cancelled() { tokio::time::sleep(Duration::from_millis(40)).await; } } => Ok(())
        }
    })
}

async fn probe(
    window: Duration,
    destination: Option<Ipv4Addr>,
    permitted: impl Fn() -> bool,
    authorize: impl Fn(&str) -> io::Result<Vec<u8>>,
    mut accept: impl FnMut(&Value, Ipv4Addr),
) -> io::Result<()> {
    if !permitted() {
        return Ok(());
    }
    let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    udp.set_broadcast(true)?;
    let addresses = interfaces()?;
    let mut targets = HashSet::new();
    if let Some(ip) = destination {
        if !lan_address(ip, &addresses) {
            return Err(denied());
        }
        targets.insert(ip);
    } else {
        targets.insert(Ipv4Addr::BROADCAST);
        for a in &addresses {
            if !a.ip.is_loopback() && a.prefixlen > 0 && a.prefixlen < 31 {
                targets.insert(a.ip | !a.netmask);
            }
        }
    }
    for endpoint in targets {
        if !permitted() {
            return Ok(());
        }
        let _ = udp.send_to(QUERY, (endpoint, DISCOVERY_PORT)).await;
    }
    let deadline = Instant::now() + window;
    let mut buffer = [0; 2049];
    let mut seen = HashSet::new();
    // An adapter may answer both limited and subnet broadcasts before
    // either proof returns. Keep both outstanding nonces bound to its socket.
    let mut pending = HashMap::<String, SocketAddr>::new();
    discovery_log!("LAN waiting, {} active IPv4 interfaces", addresses.len());
    while Instant::now() < deadline {
        let (size, from) = match timeout_at(deadline, udp.recv_from(&mut buffer)).await {
            Err(_) => break,
            Ok(Ok((n, _))) if n > 2048 => continue,
            Ok(Ok(packet)) => packet,
            Ok(Err(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused
                ) || e.raw_os_error() == Some(10040) =>
            {
                continue;
            }
            Ok(Err(e)) => return Err(e),
        };
        let SocketAddr::V4(addr) = from else { continue };
        if addr.port() != DISCOVERY_PORT
            || !lan_address(*addr.ip(), &addresses)
            || destination.is_some_and(|ip| ip != *addr.ip())
        {
            continue;
        }
        let Ok(payload) = serde_json::from_slice::<Value>(&buffer[..size]) else {
            continue;
        };
        let Some(nonce) = payload["nonce"].as_str().filter(|s| is_hex(s, 64)) else {
            continue;
        };
        if let Some(row) = payload.get("peer") {
            if pending.get(nonce) != Some(&from) {
                continue;
            }
            pending.remove(nonce);
            accept(row, *addr.ip());
        } else if seen.len() < 128 && seen.insert(nonce.to_owned()) {
            if !permitted() {
                return Ok(());
            }
            let response = authorize(nonce)?;
            pending.insert(nonce.to_owned(), from);
            if !permitted() {
                return Ok(());
            }
            let _ = udp.send_to(&response, from).await;
        }
    }
    discovery_log!("LAN challenges={} pending={}", seen.len(), pending.len());
    Ok(())
}

fn same_lan_peer(selected: &Peer, replies: Vec<Peer>) -> Option<(String, u16)> {
    replies
        .into_iter()
        .find(|peer| {
            selected.platform == "windows"
                && !selected.support_id.is_empty()
                && peer.platform == selected.platform
                && peer.fingerprint == selected.fingerprint
                && peer.support_id == selected.support_id
                && peer.port != 0
        })
        .map(|peer| (peer.host, peer.port))
}

pub(super) async fn active_lan(
    network: &Network,
    selected: &Peer,
    permitted: impl Fn() -> bool,
) -> Option<(String, u16)> {
    let mut replies = Vec::new();
    let _ = timeout(
        DEADLINE,
        local(
            network,
            Duration::from_secs(1),
            &mut replies,
            &permitted,
            None,
        ),
    )
    .await;
    if !permitted() {
        return None;
    }
    // Only the UDP source address is considered. Route::open still verifies
    // membership, the network prefix and the exact TLS certificate.
    same_lan_peer(selected, replies)
}

async fn remote(network: &Network) -> io::Result<Vec<Peer>> {
    let response = network.clients().await?;
    let entries = response
        .as_array()
        .filter(|v| v.len() <= 32)
        .ok_or_else(|| invalid("Invalid online devices."))?;
    let mut rows = Vec::new();
    for item in entries {
        let id = display_id(item["id"].as_str().unwrap_or_default())?;
        if let Some(mut peer) = parse_peer(item) {
            peer.host = id.clone();
            peer.support_id = id;
            peer.port = 443;
            rows.push(peer);
        }
    }
    discovery_log!(
        "relay raw={} accepted={} self={}",
        entries.len(),
        rows.len(),
        rows.iter()
            .filter(|p| p.fingerprint == network.profile.fingerprint())
            .count()
    );
    Ok(rows)
}

fn route_merge(known: &mut [Peer], routes: impl IntoIterator<Item = Peer>) {
    let mut invitations: HashMap<_, _> = known
        .iter()
        .filter(|p| p.online && !p.support_id.is_empty())
        .map(|p| (p.support_id.clone(), p.fingerprint.clone()))
        .collect();
    for route in routes {
        let Some(peer) = known
            .iter_mut()
            .find(|p| p.fingerprint == route.fingerprint)
        else {
            continue;
        };
        if peer.online && (!peer.support_id.is_empty() || route.support_id.is_empty()) {
            continue;
        }
        if !route.support_id.is_empty() {
            let owner = invitations
                .entry(route.support_id.clone())
                .or_insert_with(|| peer.fingerprint.clone());
            if *owner != peer.fingerprint {
                continue;
            }
        }
        // Prefer a present LAN route. Only a response for that same identity
        // can supply its missing invitation. Never resurrect a cached one.
        if peer.online {
            peer.support_id = route.support_id;
            continue;
        }
        peer.host = route.host;
        peer.port = route.port;
        peer.support_id = route.support_id;
        if peer.host.parse::<Ipv4Addr>().is_ok() {
            peer.direct_host.clone_from(&peer.host);
            peer.direct_port = peer.port;
        }
        peer.online = true;
        peer.last_seen_utc = now();
        peer.state = if peer.platform == "android" {
            "phone"
        } else {
            "unknown"
        }
        .into();
    }
}

pub(super) async fn presence(network: &Arc<Network>) -> io::Result<(Vec<Peer>, bool)> {
    presence_for(network, Duration::from_millis(1500))
        .await
        .map(|(rows, fallback, _)| (rows, fallback))
}

async fn presence_for(
    network: &Arc<Network>,
    window: Duration,
) -> io::Result<(Vec<Peer>, bool, u64)> {
    let _snapshot = network.roster_gate.read().await;
    network.check()?;
    let revision = network
        .roster_revision
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    let profile = &network.profile;
    if profile.lan_only() {
        // A live UDP response is only a candidate, never a private roster entry.
        // TLS pins the advertised certificate and pairing still requires a code.
        let mut nearby = Vec::new();
        local(network, window, &mut nearby, || true, None).await?;
        network.check()?;
        return Ok((lan_candidates(nearby), false, revision));
    }
    let old = cache_data(&profile.root)?;
    let mut known = from_cache(&old, profile.fingerprint());
    for peer in &mut known {
        peer.support_id.clear();
    }
    discovery_log!("saved={}", known.len());
    // Bound the entire search. A rejected or malformed roster is never an empty roster.
    let mut nearby = Vec::new();
    let (roster_reply, lan, relay) = tokio::join!(
        timeout(DEADLINE, network.roster()),
        timeout(DEADLINE, local(network, window, &mut nearby, || true, None)),
        timeout(DEADLINE, remote(network))
    );
    match roster_reply
        .map_err(super::relay::expired)
        .and_then(|r| r)
        .and_then(|value| roster(&value, profile.fingerprint()))
    {
        Ok(members) => {
            discovery_log!("roster={}", members.len());
            accept_members(network, revision, &members)?;
            known = reconcile(known, members);
        }
        Err(e) => {
            accept_members(network, revision, &[])?;
            discovery_log!("roster failed {:?}", e.kind());
        }
    };
    network.check()?;
    let responses = |source: &str, v: Result<io::Result<Vec<Peer>>, _>| match v
        .map_err(super::relay::expired)
        .and_then(|r| r)
    {
        Ok(rows) => {
            discovery_log!("{} routes={}", source, rows.len());
            rows
        }
        Err(e) => {
            discovery_log!("{} failed {:?}", source, e.kind());
            Vec::new()
        }
    };
    let used_lan_fallback = !matches!(&relay, Ok(Ok(_)));
    if let Ok(Ok(rows)) = &relay {
        for (i, p) in known.iter().enumerate() {
            if rows.iter().any(|r| r.fingerprint == p.fingerprint) {
                discovery_log!("row={} relay presence", i);
            }
        }
    }
    // Preserve completed nonce-bound responses if obtaining the ticket
    // consumed part of the shared three-second budget.
    if let Err(e) = lan.map_err(super::relay::expired).and_then(|v| v) {
        discovery_log!("LAN failed {:?}, retained={}", e.kind(), nearby.len());
    }
    discovery_log!("LAN routes={}", nearby.len());
    route_merge(
        &mut known,
        nearby.into_iter().chain(responses("relay", relay)),
    );
    network.check()?;
    Ok((known, used_lan_fallback, revision))
}

pub(super) async fn discover(
    network: &Arc<Network>,
    version: &str,
    save_history: bool,
) -> io::Result<(Vec<Peer>, bool)> {
    let started = Instant::now();
    let (known, mut used_lan_fallback, revision) =
        presence_for(network, Duration::from_millis(2500)).await?;
    if network.profile.lan_only() {
        return Ok((known, false));
    }
    let mut peers = stream::iter(known.into_iter().enumerate())
        .map(|(i, mut p)| async move {
            discovery_log!(
                "row={} live={} direct={} invitation={}",
                i,
                p.online,
                !p.direct_host.is_empty(),
                !p.support_id.is_empty()
            );
            if p.online
                || !p.direct_host.is_empty()
                || wan(&network.profile.root, &p.fingerprint).is_some()
            {
                let mut route = Route::new(network.clone(), p.clone());
                route.row = Some(i);
                let inspect = async {
                    if p.platform == "android" {
                        if !p.online {
                            route.open(true).await?;
                        }
                        p.online = true;
                        p.state = "phone".into();
                    } else {
                        let info = route.inspect(!p.online).await?;
                        p.note_snapshot(&info, version)?;
                    }
                    Ok::<_, io::Error>(())
                };
                // A stale saved LAN endpoint can take two seconds to time
                // out. Leave time for the signed relay fallback on live peers.
                let checked = timeout(
                    Duration::from_secs(if route.peer.online { 8 } else { 5 }),
                    inspect,
                )
                .await
                .map_err(super::relay::expired)
                .and_then(|r| r);
                match checked {
                    Ok(()) => discovery_log!("row={} metadata received", i),
                    Err(e) => discovery_log!("row={} metadata failed {:?}", i, e.kind()),
                };
            }
            (i, p)
        })
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
    peers.sort_by_key(|(i, _)| *i);
    let mut rows: Vec<_> = peers.into_iter().map(|(_, p)| p).collect();
    // The relay's live directory is cached for five seconds. A slow probe of
    // saved addresses can outlive that snapshot. Recover newly advertised
    // routes without relabelling a known live LAN route or reviving a stale ID.
    if started.elapsed() >= Duration::from_secs(5)
        && rows.iter().any(|p| !p.online)
        && let Ok(Ok(live)) = timeout(DEADLINE, remote(network)).await
    {
        used_lan_fallback = false;
        merge_missing(&mut rows, live);
    }
    network.check()?;
    if save_history
        && !rows.is_empty()
        && let Ok(_hold) = network.roster_gate.try_write()
    {
        // Avoid racing a newer scan or unpair. A cache write failure must
        // never hide a successfully refreshed device list.
        let _ = edit_cache(network, |saved| {
            revision == network.roster_revision.load(Ordering::Acquire)
                && network.approved.read().is_ok_and(|set| {
                    set.len() == rows.len()
                        && rows
                            .iter()
                            .all(|p| set.get(&p.fingerprint) == Some(&p.platform))
                })
                && remember_display(saved, &rows)
        });
    }
    Ok((rows, used_lan_fallback))
}

fn merge_missing(rows: &mut [Peer], mut live: Vec<Peer>) {
    live.retain(|route| {
        rows.iter()
            .any(|p| (!p.online || p.support_id.is_empty()) && p.fingerprint == route.fingerprint)
    });
    route_merge(rows, live);
}

pub(super) async fn lan_target(network: &Network, selected: &Peer) -> io::Result<Peer> {
    let ip = selected.host.parse::<Ipv4Addr>().map_err(|_| denied())?;
    let mut rows = Vec::new();
    local(
        network,
        Duration::from_millis(1500),
        &mut rows,
        || true,
        Some(ip),
    )
    .await?;
    network.check()?;
    selected_lan_peer(selected, rows)
}

fn selected_lan_peer(selected: &Peer, rows: Vec<Peer>) -> io::Result<Peer> {
    let mut matches = lan_candidates(rows).into_iter().filter(|p| {
        p.host == selected.host
            && (selected.fingerprint.is_empty()
                || (p.fingerprint == selected.fingerprint
                    && p.port == selected.port
                    && p.platform == selected.platform))
    });
    let peer = matches.next().ok_or_else(denied)?;
    if matches.next().is_some() {
        return Err(denied());
    }
    Ok(peer)
}

fn lan_candidates(mut rows: Vec<Peer>) -> Vec<Peer> {
    let mut seen = HashSet::new();
    rows.retain(|p| p.support_id.is_empty() && seen.insert(p.fingerprint.clone()));
    for row in &mut rows {
        row.online = true;
        row.state = "unknown".into();
        row.last_seen_utc = now();
    }
    rows
}

pub(super) fn rebind(peer: &Peer, fresh: Vec<Peer>) -> io::Result<Peer> {
    fresh
        .into_iter()
        .find(|p| {
            p.online
                && p.fingerprint == peer.fingerprint
                && p.platform == peer.platform
                && session_id(&p.support_id).is_ok()
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "The selected device is no longer available.",
            )
        })
}

fn release(v: &str) -> Option<[u32; 4]> {
    rd_update_job::version(v).ok()
}

impl Peer {
    fn note_snapshot(&mut self, data: &Value, version: &str) -> io::Result<()> {
        if data["fingerprint"] != self.fingerprint {
            return Err(denied());
        }
        let snapshot = &data["snapshot"];
        let app = rd_update_job::ExecutableSnapshot::parse(&snapshot["agent"])?;
        let remote = app.release()?;
        let current = release(version).ok_or_else(denied)?;
        let same = app.sha256 == binary()?;
        self.version = app.file_version.unwrap_or_default();
        self.sha256 = app.sha256;
        self.online = true;
        self.last_seen_utc = now();
        self.signed_in_user = string(&data["console"], "user");
        self.detail.clear();
        self.sign_in_ready = data["receiverMode"] == "signedOut"
            && data["busy"] == false
            && data["updating"] == false;
        self.independent_updater = snapshot["independentUpdater"] == true;
        // Earlier agents can return their full platform report to a version-only request.
        if snapshot["platform"]["available"] == false {
            self.hidden_service = false;
            self.state = "failed".into();
            self.detail = string(&snapshot["platform"], "message");
            return Ok(());
        }
        if let Some(mac) = snapshot["wakeAdapters"]
            .as_array()
            .and_then(|v| v.first())
            .and_then(|a| a["macAddress"].as_str())
            && let Ok(parsed) = super::preferences::normalize_mac(mac)
        {
            self.suggested_wake_mac = parsed;
        }
        self.hidden_service = self.independent_updater
            && same
            && remote == current
            && snapshot.get("serviceVersion").is_some_and(Value::is_null)
            && data["busy"] != true
            && data["updating"] != true
            && data["reclaimable"] != true;
        let state = if remote > current {
            "newer"
        } else if data["reclaimable"] == true {
            if same { "failed" } else { "available" }
        } else if data["busy"] == true || data["updating"] == true {
            "busy"
        } else if same {
            if snapshot.get("serviceVersion").is_none()
                || snapshot["serviceVersion"].as_str().and_then(release) == Some(remote)
            {
                "current"
            } else {
                "failed"
            }
        } else if remote < current {
            "available"
        } else {
            "conflict"
        };
        self.state =
            if state == "available" && self.independent_updater && data["canCheckNow"] != true {
                "scheduled"
            } else {
                state
            }
            .into();
        Ok(())
    }
}

#[derive(Clone, Deserialize, serde::Serialize)]
pub(super) struct Endpoint {
    pub host: String,
    pub port: u16,
}

pub(super) fn wan(root: &Path, id: &str) -> Option<Endpoint> {
    let data = enrollment::read(&root.join("device-wan-addresses.dpapi")).ok()?;
    saved_wan(&data, id)
}

fn saved_wan(data: &[u8], id: &str) -> Option<Endpoint> {
    if !is_hex(id, 64) {
        return None;
    }
    let mut entries: HashMap<String, Value> = serde_json::from_slice(data).ok()?;
    let mut endpoint: Endpoint =
        serde_json::from_value(entries.remove(&id.to_ascii_uppercase())?).ok()?;
    endpoint.host = super::preferences::host(&endpoint.host).ok()?;
    (endpoint.port != 0).then_some(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fleet_status_respects_snapshot_binding_platform_and_update_schedule() {
        let mut peer = Peer {
            fingerprint: "AB".repeat(32),
            ..Peer::default()
        };
        let mut reply = json!({
            "fingerprint":peer.fingerprint, "busy":false, "updating":false, "reclaimable":true,
            "snapshot":{"independentUpdater":true, "agent":{
                "path":r"C:\Test\RemoteDebugger.exe", "size":17, "sha256":"CD".repeat(32),
                "fileVersion":"0.12.6.0", "signerThumbprint":rd_update_job::DEBUGGER_PUBLISHER
            }}
        });
        peer.note_snapshot(&reply, "0.12.7").unwrap();
        assert_eq!(peer.state, "scheduled");
        reply["canCheckNow"] = true.into();
        peer.note_snapshot(&reply, "0.12.7").unwrap();
        assert_eq!(peer.state, "available");
        reply["snapshot"]["platform"] = json!({"available":false,"message":"Unavailable"});
        peer.note_snapshot(&reply, "0.12.7").unwrap();
        assert_eq!(peer.state, "failed");
        assert_eq!(peer.detail, "Unavailable");
        reply["snapshot"]["agent"]["size"] = json!(0);
        assert!(peer.note_snapshot(&reply, "0.12.7").is_err());
        reply["snapshot"]["agent"]["size"] = json!(17);
        reply["fingerprint"] = "EF".repeat(32).into();
        assert!(peer.note_snapshot(&reply, "0.12.7").is_err());
    }

    #[test]
    fn directed_broadcast_is_not_a_peer_even_without_a_broadcast_hint() {
        let network = [Ifv4Addr {
            ip: Ipv4Addr::new(192, 0, 2, 65),
            prefixlen: 26,
            netmask: Ipv4Addr::new(255, 255, 255, 192),
            broadcast: None,
        }];
        assert!(lan_address(Ipv4Addr::new(192, 0, 2, 126), &network));
        let broadcast = Ipv4Addr::new(192, 0, 2, 127);
        assert!(!lan_address(broadcast, &network));
        assert!(!unicast(broadcast, &network));
    }

    #[test]
    fn lan_candidates_do_not_import_private_invitations_or_duplicate_devices() {
        let peer = Peer {
            fingerprint: "F".repeat(64),
            host: "192.168.10.11".into(),
            port: 45832,
            platform: "windows".into(),
            ..Peer::default()
        };
        let changed = Peer {
            fingerprint: "A".repeat(64),
            ..peer.clone()
        };
        let manual = Peer {
            host: peer.host.clone(),
            ..Default::default()
        };
        assert!(selected_lan_peer(&peer, vec![changed.clone()]).is_err());
        assert!(selected_lan_peer(&manual, vec![peer.clone(), changed]).is_err());
        assert_eq!(
            selected_lan_peer(&manual, vec![peer.clone()])
                .unwrap()
                .fingerprint,
            peer.fingerprint
        );
        let private = Peer {
            support_id: "RD-1111-2222-3333-4444".into(),
            ..peer.clone()
        };
        let rows = lan_candidates(vec![private, peer.clone(), peer]);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].online && rows[0].support_id.is_empty());
        assert!(
            rows[0].route.is_empty(),
            "discovery is not a past connection"
        );
    }

    #[test]
    fn active_lan_requires_the_approved_windows_id_and_invitation() {
        let current = Peer {
            host: "192.0.2.3".into(),
            port: 45832,
            platform: "windows".into(),
            fingerprint: "A".repeat(64),
            support_id: "RD-1234-1234-1234-1234".into(),
            ..Peer::default()
        };
        let mut replies = vec![
            Peer {
                fingerprint: "B".repeat(64),
                ..current.clone()
            },
            Peer {
                support_id: "RD-4321-4321-4321-4321".into(),
                ..current.clone()
            },
            Peer {
                platform: "android".into(),
                ..current.clone()
            },
        ];
        assert!(same_lan_peer(&current, replies.clone()).is_none());
        replies.push(current.clone());
        assert_eq!(
            same_lan_peer(&current, replies),
            Some((current.host, current.port))
        );
    }
    #[test]
    fn stored_routes_never_bleed_into_another_devices_settings() {
        let a = "A".repeat(64);
        let b = "B".repeat(64);
        let data = serde_json::to_vec(&json!({
            a.clone(): {"host":"HOST.example.test","port":55999,"extension":42},
            b.clone(): {"host":"bad..example.test","port":45832},
            "unknown-format":{"old":true}
        }))
        .unwrap();
        let endpoint = saved_wan(&data, &a.to_ascii_lowercase()).unwrap();
        assert_eq!(
            (endpoint.host.as_str(), endpoint.port),
            ("host.example.test", 55999)
        );
        assert!(saved_wan(&data, &b).is_none());
        assert!(saved_wan(&data, &"D".repeat(64)).is_none());
    }

    #[test]
    fn retry_of_offline_selection_only_uses_a_fresh_matching_invitation() {
        let cached = Peer {
            name: "Desktop".into(),
            fingerprint: "A".repeat(64),
            platform: "windows".into(),
            host: "192.0.2.1".into(),
            support_id: "RD-1111-2222-3333-4444".into(),
            ..Default::default()
        };
        let live = Peer {
            online: true,
            host: "192.0.2.5".into(),
            support_id: "RD-AAAA-BBBB-CCCC-DDDD".into(),
            ..cached.clone()
        };
        let other = Peer {
            fingerprint: "B".repeat(64),
            ..live.clone()
        };
        let phone = Peer {
            platform: "android".into(),
            ..live.clone()
        };
        let stale = Peer {
            support_id: String::new(),
            ..live.clone()
        };
        let mut rows = vec![other, phone, stale, cached.clone()];
        assert!(rebind(&cached, rows.clone()).is_err());
        rows.push(live.clone());
        let chosen = rebind(&cached, rows).unwrap();
        assert_eq!(
            (chosen.host, chosen.support_id),
            (live.host, live.support_id)
        );
    }

    #[test]
    fn late_appearances_and_rotated_invitations_cannot_change_target_or_clobber_lan() {
        let mut local = Peer {
            fingerprint: "A".repeat(64),
            platform: "windows".into(),
            host: "192.0.2.1".into(),
            online: true,
            state: "current".into(),
            support_id: "RD-1234-1234-1234-1234".into(),
            ..Peer::default()
        };
        let mut other = local.clone();
        other.fingerprint = "B".repeat(64);
        other.online = false;
        let mut known = vec![local.clone(), other.clone()];
        let relay = Peer {
            host: "RD-4321-4321-4321-4321".into(),
            support_id: "RD-4321-4321-4321-4321".into(),
            port: 443,
            ..local.clone()
        };
        let mut freshly_seen = relay.clone();
        freshly_seen.fingerprint = other.fingerprint.clone();
        merge_missing(&mut known, vec![relay.clone(), freshly_seen.clone()]);
        assert_eq!(known[0].host, local.host);
        assert_eq!(known[0].state, "current");
        assert!(known[1].online);
        assert_eq!(known[1].support_id, relay.support_id);
        assert!(rebind(&local, vec![freshly_seen]).is_err());
        assert_eq!(
            rebind(&local, vec![relay.clone()]).unwrap().support_id,
            relay.support_id
        );
        local.platform = "android".into();
        assert!(rebind(&local, vec![relay]).is_err());
    }
    #[test]
    fn membership_owns_names_and_routes_are_direct_first() {
        let fp = "A".repeat(64);
        let row = json!({"name":"  Approved  ","fingerprint":fp,"platform":"windows"});
        let mut known = roster(&json!({"devices":[row]}), "self").unwrap();
        known[0].support_id = "RD-1111-1111-1111-1111".into();
        let direct = Peer {
            fingerprint: fp.clone(),
            name: "untrusted".into(),
            host: "192.0.2.1".into(),
            port: 45832,
            ..Peer::default()
        };
        let relay = Peer {
            fingerprint: fp.clone(),
            host: "RD-1234-1234-1234-1234".into(),
            support_id: "RD-1234-1234-1234-1234".into(),
            port: 443,
            ..Peer::default()
        };
        route_merge(
            &mut known,
            [
                direct,
                relay,
                Peer {
                    fingerprint: "B".repeat(64),
                    ..Default::default()
                },
            ],
        );
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].name, "Approved");
        assert_eq!(known[0].host, "192.0.2.1");
        assert_eq!(known[0].support_id, "RD-1234-1234-1234-1234");
        let mut second = known[0].clone();
        second.fingerprint = "B".repeat(64);
        second.online = false;
        let duplicate = second.clone();
        known.push(second);
        route_merge(&mut known, [duplicate]);
        assert!(!known[1].online);
        assert!(roster(&json!({"devices":[row,row]}), "self").is_err());
        assert!(roster(&json!({"devices":[{"name":"untrusted\u{202e}","fingerprint":fp,"platform":"windows"}]}),"self").is_err());
    }
    #[test]
    fn maintenance_requires_a_unique_remote_windows_member() {
        let local = "A".repeat(64);
        let target = "B".repeat(64);
        let mut row = json!({"fingerprint":target,"platform":"windows","name":"PC"});
        let reply = json!({"devices":[row]});
        assert_eq!(maintenance_name(&reply, &local, &target).unwrap(), "PC");
        assert!(maintenance_name(&reply, &target, &target).is_err());
        assert!(maintenance_name(&reply, &local, &"C".repeat(64)).is_err());
        assert!(maintenance_name(&json!({"devices":[row,row]}), &local, &target).is_err());
        row["platform"] = "android".into();
        assert!(maintenance_name(&json!({"devices":[row]}), &local, &target).is_err());
    }

    #[test]
    fn cached_device_is_offline_and_removed_identity_stays_removed() {
        let id = "A".repeat(64);
        let mut devices = vec![
            json!({"online":true,"peer":{"name":"PC","fingerprint":id,"host":"192.0.2.1","port":45832,"extension":{"nested":42}},"extension":42}),
        ];
        let p = &from_cache(&devices, "self")[0];
        assert!(!p.online);
        assert!(note_contact(&mut devices, p, "Direct LAN", &now(), true));
        let device = devices.remove(0);
        assert_eq!(device["lastRoute"], "Direct LAN");
        assert_eq!(device["extension"], 42);
        assert_eq!(device["peer"]["extension"]["nested"], 42);
        let mut rows = vec![
            device.clone(),
            json!({"removed":true,"peer":{"fingerprint":id.to_lowercase()}}),
        ];
        assert!(!note_contact(&mut rows, p, "Relay", &now(), true));
        assert_eq!(rows[0], device);
        assert!(
            from_cache(
                &[device, json!({"removed":true,"peer":{"fingerprint":id}})],
                "self"
            )
            .is_empty()
        );
    }

    #[test]
    fn refresh_keeps_seen_time_without_storing_an_invitation_or_overwriting_a_later_session() {
        let mut row = Peer {
            name: "Online PC".into(),
            platform: "windows".into(),
            fingerprint: "A".repeat(64),
            host: "192.0.2.3".into(),
            port: 45832,
            support_id: "RD-1234-1234-1234-1234".into(),
            online: true,
            last_seen_utc: "2026-01-02T03:04:05Z".into(),
            version: "0.12.7.0".into(),
            sha256: "B".repeat(64),
            state: "current".into(),
            ..Default::default()
        };
        let mut saved = Vec::new();
        assert!(remember_display(&mut saved, std::slice::from_ref(&row)));
        let cached = &from_cache(&saved, "self")[0];
        assert!(!cached.online && cached.host.is_empty() && cached.support_id.is_empty());
        assert_eq!(cached.version, row.version);
        assert_eq!(cached.last_seen_utc, row.last_seen_utc);
        let later = "2026-01-02T04:04:05+00:00";
        assert!(note_contact(&mut saved, &row, "Direct LAN", later, true));
        assert!(!remember_display(&mut saved, std::slice::from_ref(&row)));
        row.name = "Renamed".into();
        assert!(remember_display(&mut saved, std::slice::from_ref(&row)));
        assert_eq!(saved[0]["peer"]["host"], row.host);
        assert_eq!(saved[0]["lastConnectionUtc"], later);
        assert_eq!(saved[0]["lastSeenUtc"], later);
        saved[0]["removed"] = json!(true);
        row.name = "Old".into();
        assert!(!remember_display(&mut saved, &[row]));
    }

    #[test]
    fn first_contact_preserves_other_history_and_roundtrips_in_the_fleet_schema() {
        let old = json!({"peer":{"fingerprint":"B".repeat(64),"extension":42},"removed":true});
        let mut saved = vec![old.clone()];
        let peer = Peer {
            name: "New PC".into(),
            fingerprint: "A".repeat(64),
            platform: "windows".into(),
            host: "192.0.2.7".into(),
            port: 45832,
            direct_host: "192.0.2.7".into(),
            direct_port: 45832,
            ..Default::default()
        };
        let started = "2026-01-02T03:04:05Z";
        assert!(note_contact(&mut saved, &peer, "Direct LAN", started, true));
        assert_eq!(saved[0], old);
        assert_eq!(saved.len(), 2);
        let p = &from_cache(&saved, "self")[0];
        assert_eq!(p.direct_port, 45832);
        assert_eq!(p.route, "Direct LAN");
        assert_eq!(p.last_seen_utc, p.last_connection_utc);
        assert!(OffsetDateTime::parse(&p.last_seen_utc, &Rfc3339).is_ok());
        assert!(!note_contact(&mut saved, &peer, "Relay", "stale", false));
        assert_eq!(saved[1]["lastRoute"], "Direct LAN");
        assert!(note_contact(&mut saved, &peer, "Relay", started, false));
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[1]["lastRoute"], "Relay");
        assert_eq!(saved[1]["lastConnectionUtc"], started);
        assert_ne!(saved[1]["lastSeenUtc"], started);
        assert!(forget_contact(&mut saved, &peer.fingerprint.to_lowercase()));
        assert!(!note_contact(&mut saved, &peer, "Relay", started, false));
        assert_eq!(saved, [old]);
    }

    #[test]
    fn unpair_pins_one_identity_and_requires_a_complete_snapshot_without_it() {
        use crate::relay::roster_body;
        let local = "A".repeat(64);
        let remove = "B".repeat(64);
        let body = roster_body(&local, Some(&remove.to_lowercase())).unwrap();
        assert_eq!(
            body,
            format!(r#"{{"controllerFingerprint":"{local}","remove":"{remove}"}}"#).as_bytes()
        );
        assert!(roster_body(&local, Some(&local.to_lowercase())).is_err());
        assert!(roster_body(&local, Some("non-id")).is_err());
        let other = json!({"fingerprint":"C".repeat(64),"name":"Other","platform":"windows"});
        let target = json!({"fingerprint":remove.to_lowercase(),"name":"PC","platform":"windows"});
        for bad in [
            json!({}),
            json!({"devices":[target]}),
            json!({"devices":[other,other]}),
            json!({"devices":[{"name":"PC"}]}),
        ] {
            assert!(confirmed_removal(&bad, &local, &remove).is_err());
        }
        let fresh = confirmed_removal(&json!({"devices":[other]}), &local, &remove).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].name, "Other");
    }
}
