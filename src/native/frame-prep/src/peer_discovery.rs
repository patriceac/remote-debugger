//! Normalize and deduplicate authenticated LAN responses for CLI pairing.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, io, net::Ipv4Addr, time::Duration};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Peer {
    name: String,
    #[serde(default)]
    host: String,
    port: i32,
    fingerprint: String,
    #[serde(default)]
    support_id: String,
    #[serde(default)]
    platform: String,
}

fn hash(v: &str) -> bool {
    v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Peer {
    fn lan(row: &Value, address: Ipv4Addr) -> Option<Self> {
        let mut peer: Self = serde_json::from_value(row.clone()).ok()?;
        if !(1..=65535).contains(&peer.port)
            || !hash(&peer.fingerprint)
            || !(1..=128).contains(&peer.name.encode_utf16().count())
        {
            return None;
        }
        if !peer.support_id.is_empty() {
            peer.support_id = rd_controller::display_id(&peer.support_id).ok()?;
        }
        peer.host = address.to_string();
        Some(peer)
    }
}

fn distinct(mut peers: Vec<Peer>) -> Vec<Peer> {
    let mut identities = HashSet::new();
    let mut invitations = HashSet::new();
    peers.retain(|p| {
        let invitation = p.support_id.to_ascii_uppercase();
        if invitations.contains(&invitation) {
            return false;
        }
        let key = if p.fingerprint.len() == 64 {
            p.fingerprint.to_ascii_uppercase()
        } else {
            format!("endpoint:{}:{}", p.host.to_ascii_uppercase(), p.port)
        };
        if !identities.insert(key) {
            return false;
        }
        if !invitation.is_empty() {
            invitations.insert(invitation);
        }
        true
    });
    peers
}

pub(super) fn nearby(
    root: &std::path::Path,
    milliseconds: u64,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(bool, Value)> {
    let mut peers: Vec<Peer> = Vec::new();
    let private = rd_controller::Controller::nearby(
        root,
        Duration::from_millis(milliseconds),
        cancelled,
        |row, addr| {
            collect(&mut peers, row, addr);
        },
    )?;
    Ok((private, json!(distinct(peers))))
}

fn collect(peers: &mut Vec<Peer>, row: &Value, addr: Ipv4Addr) {
    if let Some(peer) = Peer::lan(row, addr) {
        if let Some(previous) = peers.iter_mut().find(|p| p.host == peer.host) {
            *previous = peer;
        } else {
            peers.push(peer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_nearby_uses_verified_addresses_and_unique_identities() {
        let row = json!({"name":"PC","fingerprint":"A".repeat(64),"host":"bad","port":45832,"supportId":"RD-0123-4567-89AB-CDEF"});
        let mut peers = Vec::new();
        for address in [Ipv4Addr::new(192, 0, 2, 1), Ipv4Addr::new(192, 0, 2, 2)] {
            collect(&mut peers, &row, address);
        }
        let unique = distinct(peers);
        assert_eq!(unique.len(), 1);
        assert_eq!(unique[0].host, "192.0.2.1");
    }
}
