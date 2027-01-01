//! Device-scoped preferences in the existing user's DPAPI stores. Reading or
//! editing these never changes roster membership or contacts a receiver.
use super::{Controller, Peer, denied, enrollment, invalid, is_hex, relay::expired};
use if_addrs::IfAddr;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{io, net::Ipv4Addr, path::Path, sync::Mutex, time::Duration};
use tokio::{
    net::{UdpSocket, lookup_host},
    time::timeout,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetIfEntry2, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, MIB_IF_ROW2,
};

const NICK: &str = "device-cursor-names.dpapi";
const DIRECT: &str = "device-wan-addresses.dpapi";
const WAKE: &str = "device-wake-settings.dpapi";
static STORE: Mutex<()> = Mutex::new(());

pub fn automatic_wan_enabled(root: &Path) -> bool {
    // Both the CLI and the route selector fail closed for an unreadable
    // marker or a broken link.
    matches!(std::fs::symlink_metadata(root.join("automatic-wan.disabled")),
        Err(e) if e.kind() == io::ErrorKind::NotFound)
}

#[derive(Default, Clone, Debug, Eq, PartialEq)]
pub struct DeviceOptions {
    pub nickname: String,
    pub direct: String,
    pub wake: Option<WakeSettings>,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WakeSettings {
    pub mac_address: String,
    #[serde(default)]
    pub destination: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub helper_fingerprint: String,
}

fn default_port() -> u16 {
    9
}

pub(super) fn normalize_mac(value: &str) -> io::Result<String> {
    let compact = value.trim().replace([':', '-'], "");
    if !is_hex(&compact, 12) {
        return Err(invalid("Invalid unicast MAC address."));
    }
    let mut bytes = [0u8; 6];
    hex::decode_to_slice(compact, &mut bytes).map_err(|_| denied())?;
    if bytes == [0; 6] || (bytes[0] & 1) != 0 {
        return Err(invalid("Invalid unicast MAC address."));
    }
    Ok(bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":"))
}

pub(super) fn host(value: &str) -> io::Result<String> {
    if value.is_empty() || value.len() > 253 {
        return Err(invalid("Invalid host name."));
    }
    if value.parse::<Ipv4Addr>().is_err() {
        let value = value.strip_suffix('.').unwrap_or(value);
        if value.bytes().all(|c| c.is_ascii_digit() || c == b'.')
            || value.split('.').any(|p| {
                p.is_empty()
                    || p.len() > 63
                    || p.starts_with('-')
                    || p.ends_with('-')
                    || !p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
        {
            return Err(invalid("Invalid IPv4 address or host name."));
        }
    }
    Ok(value.to_ascii_lowercase())
}

fn direct(value: &str) -> io::Result<Option<Value>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let (name, port) = if let Some((name, port)) = value.split_once(':') {
        if !port.bytes().all(|c| c.is_ascii_digit()) {
            return Err(invalid("Invalid direct port."));
        }
        (
            name,
            port.parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| invalid("Invalid direct port."))?,
        )
    } else {
        (value, 45832)
    };
    Ok(Some(json!({"host":host(name)?,"port":port})))
}

impl WakeSettings {
    pub fn new(mac_address: &str, destination: &str, port: u16) -> io::Result<Self> {
        Self {
            mac_address: mac_address.into(),
            destination: destination.into(),
            port,
            helper_fingerprint: String::new(),
        }
        .validated()
    }

    fn validated(mut self) -> io::Result<Self> {
        self.mac_address = normalize_mac(&self.mac_address)?;
        self.destination = self.destination.trim().to_owned();
        if !self.destination.is_empty() {
            self.destination = host(&self.destination)?;
        }
        if self.port == 0
            || (!self.helper_fingerprint.is_empty() && !is_hex(&self.helper_fingerprint, 64))
        {
            return Err(invalid("Invalid Wake destination or helper."));
        }
        self.helper_fingerprint.make_ascii_uppercase();
        Ok(self)
    }
}

fn read(root: &Path, file: &str) -> io::Result<Map<String, Value>> {
    match enrollment::read(&root.join(file)) {
        Ok(raw) => Ok(serde_json::from_slice(&raw)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(e),
    }
}

pub(super) fn get_wake(root: &Path, id: &str) -> io::Result<Option<WakeSettings>> {
    read(root, WAKE)?
        .remove(id)
        .map(|row| {
            let value: WakeSettings = serde_json::from_value(row)?;
            value.validated()
        })
        .transpose()
}

fn merge(rows: &mut Map<String, Value>, id: &str, value: Option<Value>) {
    if let Some(value) = value {
        if let (Some(Value::Object(existing)), Value::Object(delta)) = (rows.get_mut(id), &value) {
            existing.extend(delta.clone());
        } else {
            rows.insert(id.to_owned(), value);
        }
    } else {
        rows.remove(id);
    }
}

fn update(root: &Path, file: &str, id: &str, value: Option<Value>) -> io::Result<()> {
    let mut rows = read(root, file)?;
    merge(&mut rows, id, value);
    enrollment::save(root, file, &mut serde_json::to_vec(&rows)?)
}

impl Controller {
    pub fn record_restart(&self, id: &str, seconds: f64) -> io::Result<()> {
        self.network.check()?;
        let _guard = STORE.lock().map_err(|_| denied())?;
        let approved = self.network.approved.read().map_err(|_| denied())?;
        if !approved.get(id).is_some_and(|platform| platform == "windows")
            || !(0.25..3600.).contains(&seconds)
        {
            return Err(denied());
        }
        let root = &self.network.profile.root;
        let file = "update-timings.dpapi";
        let mut rows = read(root, file)?;
        learn_restart(&mut rows, id, seconds);
        enrollment::save(root, file, &mut serde_json::to_vec(&rows)?)
    }

    /// This is a local view of the last authenticated roster. Unknown or
    /// cached-only identities cannot change settings or receive wake requests.
    pub fn may_manage(&self, peer: &Peer) -> bool {
        self.network
            .approved
            .read()
            .is_ok_and(|set| set.get(&peer.fingerprint) == Some(&peer.platform))
    }

    fn device_root(&self, peer: &Peer) -> io::Result<&Path> {
        self.network.check()?;
        if !self.may_manage(peer) {
            return Err(denied());
        }
        Ok(&self.network.profile.root)
    }

    pub fn device_options(&self, peer: &Peer) -> io::Result<DeviceOptions> {
        let root = self.device_root(peer)?;
        let _guard = STORE.lock().map_err(|_| denied())?;
        let id = &peer.fingerprint;
        let nickname = read(root, NICK)?
            .get(id)
            .and_then(|v| v.as_str())
            .filter(|s| s.encode_utf16().count() <= 28 && !s.chars().any(char::is_control))
            .unwrap_or_default()
            .to_owned();
        let direct = super::discovery::wan(root, id)
            .map(|a| format!("{}:{}", a.host, a.port))
            .unwrap_or_default();
        let wake = if peer.platform == "windows" {
            get_wake(root, id)?
        } else {
            None
        };
        Ok(DeviceOptions {
            nickname,
            direct,
            wake,
        })
    }

    pub fn save_cursor_name(&self, peer: &Peer, value: &str) -> io::Result<()> {
        let value = value.trim();
        if value.encode_utf16().count() > 28 || value.chars().any(char::is_control) {
            return Err(invalid("Invalid cursor nickname."));
        }
        let root = self.device_root(peer)?;
        let _guard = STORE.lock().map_err(|_| denied())?;
        update(
            root,
            NICK,
            &peer.fingerprint,
            (!value.is_empty()).then(|| json!(value)),
        )
    }

    pub fn save_direct_address(&self, peer: &Peer, value: &str) -> io::Result<()> {
        let address = direct(value)?;
        let root = self.device_root(peer)?;
        let _guard = STORE.lock().map_err(|_| denied())?;
        update(root, DIRECT, &peer.fingerprint, address)
    }

    pub fn save_wake_settings(&self, peer: &Peer, settings: &WakeSettings) -> io::Result<()> {
        if peer.platform != "windows" || !settings.helper_fingerprint.is_empty() {
            return Err(denied());
        }
        let settings = settings.clone().validated()?;
        let root = self.device_root(peer)?;
        let _guard = STORE.lock().map_err(|_| denied())?;
        let id = &peer.fingerprint;
        if get_wake(root, id)?.is_some_and(|s| !s.helper_fingerprint.is_empty()) {
            return Err(denied());
        }
        update(root, WAKE, id, Some(serde_json::to_value(settings)?))
    }

    /// Called only on an explicit Wake action. Saves and discovery cannot
    /// dispatch a packet. The displayed address must still match storage.
    pub fn send_saved_wake(&self, peer: &Peer, shown: &WakeSettings) -> io::Result<()> {
        if peer.platform != "windows" || !shown.helper_fingerprint.is_empty() {
            return Err(denied());
        }
        let same = || {
            let root = self.device_root(peer)?;
            let _guard = STORE.lock().map_err(|_| denied())?;
            if get_wake(root, &peer.fingerprint)?.as_ref() != Some(shown) {
                return Err(denied());
            }
            Ok(())
        };
        Self::send_wake(&self.runtime, shown, same).map(|_| ())
    }

    /// The CLI takes an explicit MAC, never a saved grant or a remote helper.
    pub(super) fn send_cli_wake(&self, settings: WakeSettings) -> io::Result<Value> {
        if !settings.helper_fingerprint.is_empty() {
            return Err(denied());
        }
        Self::send_wake(&self.runtime, &settings.validated()?, || self.check_role())
    }

    pub(super) fn send_wake(
        runtime: &tokio::runtime::Runtime,
        shown: &WakeSettings,
        authorize: impl Fn() -> io::Result<()>,
    ) -> io::Result<Value> {
        authorize()?;
        runtime.block_on(async {
            timeout(Duration::from_secs(20), shown.transmit(authorize))
                .await
                .map_err(expired)?
        })
    }
}

fn learn_restart(rows: &mut Map<String, Value>, id: &str, seconds: f64) {
    let estimate = rows.get(id)
        .and_then(|row| row["restart"].as_f64())
        .filter(|old| (0.25..3600.).contains(old))
        .map_or(seconds, |old| (old + seconds) / 2.);
    merge(rows, id, Some(serde_json::json!({"restart": estimate})));
}

#[test]
fn restart_history_preserves_other_stages_and_devices() {
    let mut rows = Map::new();
    learn_restart(&mut rows, "a", 10.);
    rows.get_mut("a").unwrap()["reconnect"] = serde_json::json!(4);
    learn_restart(&mut rows, "b", 30.);
    learn_restart(&mut rows, "a", 20.);
    assert_eq!(rows["a"], serde_json::json!({"restart":15., "reconnect":4}));
    assert_eq!(rows["b"]["restart"], 30.);
}

#[test]
fn restart_estimates_survive_an_encrypted_profile_round_trip() -> io::Result<()> {
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&root)?;
    let result = (|| {
        let file = "update-timings.dpapi";
        let mut rows = read(&root, file)?;
        learn_restart(&mut rows, "pc", 12.);
        enrollment::save(&root, file, &mut serde_json::to_vec(&rows)?)?;
        let raw = enrollment::read(&root.join(file))?;
        let approved = std::collections::HashMap::from([("pc".into(), "windows".into())]);
        let loaded = super::active_timings(&raw, &["pc"], &approved)?;
        assert_eq!(loaded["pc"]["restart"], 12.);
        Ok::<_, io::Error>(())
    })();
    std::fs::remove_file(root.join("update-timings.dpapi"))?;
    std::fs::remove_dir(root)?;
    result
}

impl WakeSettings {
    /// Local packet delivery for an already authorized receiver operation.
    /// No remote helper or saved grant is selected here.
    pub async fn send_local(self) -> io::Result<Value> {
        if !self.helper_fingerprint.is_empty() {
            return Err(denied());
        }
        self.validated()?.transmit(|| Ok(())).await
    }

    async fn transmit(&self, authorize: impl Fn() -> io::Result<()>) -> io::Result<Value> {
        let packet = packet(&self.mac_address)?;
        let destinations = destinations(self).await?;
        authorize()?;
        if destinations.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NetworkUnreachable,
                "No IPv4 network is available to send wake packets.",
            ));
        }
        let mut sent = 0;
        let mut targets = Vec::new();
        for (source, address) in destinations {
            let Ok(socket) = UdpSocket::bind((source, 0)).await else {
                continue;
            };
            if socket.set_broadcast(true).is_err() {
                continue;
            }
            let before = sent;
            for _ in 0..3 {
                if socket.send_to(&packet, (address, self.port)).await.is_err() {
                    break;
                }
                sent += 1;
            }
            // Like WakeOnLan.SendAsync, count partial sends, but only
            // list a destination once a full burst was successful.
            if sent - before == 3 && !targets.contains(&address) {
                targets.push(address);
            }
        }
        if sent == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Wake packets could not be sent.",
            ));
        }
        Ok(json!({"packetsSent":sent,"destinations":targets,"port":self.port}))
    }
}

fn packet(value: &str) -> io::Result<[u8; 102]> {
    let mac = hex::decode(normalize_mac(value)?.replace(':', "")).map_err(|_| denied())?;
    let mut packet = [0xff; 102];
    for copy in packet[6..].as_chunks_mut::<6>().0 {
        copy.copy_from_slice(&mac);
    }
    Ok(packet)
}

async fn destinations(settings: &WakeSettings) -> io::Result<Vec<(Ipv4Addr, Ipv4Addr)>> {
    let mut endpoints = Vec::new();
    if !settings.destination.is_empty() {
        for address in lookup_host((settings.destination.as_str(), settings.port)).await? {
            if let std::net::IpAddr::V4(ip) = address.ip()
                && !endpoints.contains(&(Ipv4Addr::UNSPECIFIED, ip))
            {
                endpoints.push((Ipv4Addr::UNSPECIFIED, ip));
            }
            if endpoints.len() == 8 {
                break;
            }
        }
        return Ok(endpoints);
    }
    for adapter in if_addrs::get_if_addrs()? {
        if !adapter.is_oper_up() || adapter.is_loopback() {
            continue;
        }
        let (Some(index), IfAddr::V4(addr)) = (adapter.index, adapter.addr) else {
            continue;
        };
        if !(1..31).contains(&addr.prefixlen) {
            continue;
        }
        let mut row = MIB_IF_ROW2 {
            InterfaceIndex: index,
            ..Default::default()
        };
        // SAFETY: GetIfEntry2 fills the local, initialized interface structure.
        if unsafe { GetIfEntry2(&mut row) } != 0
            || !matches!(row.Type, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
            || row.PhysicalAddressLength != 6
            || row.PhysicalAddress[0] & 1 != 0
            || row.PhysicalAddress[..6] == [0; 6]
        {
            continue;
        }
        let endpoint = (addr.ip, addr.ip | !addr.netmask);
        if !endpoints.contains(&endpoint) {
            endpoints.push(endpoint);
        }
        if endpoints.len() == 32 {
            break;
        }
    }
    Ok(endpoints)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wake_packet_and_routes_are_validated_offline() {
        let bytes = packet("02-01-02-03-04-FE").unwrap();
        assert_eq!(&bytes[..6], &[0xff; 6]);
        assert!(
            bytes[6..]
                .as_chunks::<6>()
                .0
                .iter()
                .all(|s| *s == [2, 1, 2, 3, 4, 0xfe])
        );
        assert!(packet("01:00:00:00:00:01").is_err() && packet("000000000000").is_err());
        assert_eq!(
            direct(" Example.test ").unwrap().unwrap(),
            json!({"host":"example.test","port":45832})
        );
        for value in [
            "peer:0",
            "a:65536",
            "[::1]:3",
            "https://example.test",
            "user@peer",
            "..host",
        ] {
            assert!(direct(value).is_err());
        }
    }
    #[test]
    fn changing_a_single_address_preserves_other_records_and_newer_metadata() {
        let mut rows: Map<String, Value> =
            serde_json::from_value(json!({"a":{"port":4,"other":"keep"},"b":{"port":7}})).unwrap();
        merge(&mut rows, "a", direct("example.test:20").unwrap());
        assert_eq!(rows["a"]["other"], "keep");
        assert_eq!(rows["b"]["port"], 7);
        merge(&mut rows, "a", None);
        assert!(rows.get("a").is_none());
        assert_eq!(rows["b"]["port"], 7);
    }
}
