//! Windows panel discovery shares the controller's authenticated UDP exchange.
//! The caller owns protected signing keys and the async relay HTTP request.
mod resume;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io,
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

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

    fn same(&self, candidate: &Self) -> bool {
        if self.fingerprint.len() == 64 {
            return self
                .fingerprint
                .eq_ignore_ascii_case(&candidate.fingerprint);
        }
        if !self.support_id.is_empty() {
            return self.support_id.eq_ignore_ascii_case(&candidate.support_id);
        }
        if self.port != candidate.port
            || self.host.trim().is_empty()
            || candidate.host.trim().is_empty()
        {
            return false;
        }
        match (
            self.host.parse::<IpAddr>(),
            candidate.host.parse::<IpAddr>(),
        ) {
            (Ok(a), Ok(b)) => a.to_canonical() == b.to_canonical(),
            _ => self
                .host
                .trim_end_matches('.')
                .eq_ignore_ascii_case(candidate.host.trim_end_matches('.')),
        }
    }
}

fn relay(rows: &[u8]) -> Option<Vec<Peer>> {
    let list: Vec<Value> = serde_json::from_slice(rows).ok()?;
    if list.len() > 32 {
        return None;
    }
    list.iter()
        .map(|row| {
            let name = row["name"].as_str()?;
            if name.trim().is_empty()
                || name.encode_utf16().count() > 128
                || name.chars().any(char::is_control)
            {
                return None;
            }
            let support_id = rd_controller::display_id(row["id"].as_str()?).ok()?;
            let fingerprint = row["fingerprint"]
                .as_str()
                .filter(|v| hash(v))
                .unwrap_or_default()
                .to_ascii_uppercase();
            let platform = if name.ends_with(" (Android)") {
                "android"
            } else {
                ""
            };
            Some(Peer {
                name: name.into(),
                host: support_id.clone(),
                port: 443,
                fingerprint,
                support_id,
                platform: platform.into(),
            })
        })
        .collect()
}

// Prefer the first address (direct, then LAN, then relay). A rejected row
// must not reserve its invitation and hide a subsequent valid one.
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scan {
    known: Option<Vec<String>>,
    direct: Vec<Peer>,
    lan: Option<Vec<Peer>>,
    relay: Option<Vec<Peer>>,
    private_internet: bool,
    relay_failed: bool,
}

impl Scan {
    fn step(self) -> Value {
        let mut rows = self.direct;
        let next = |source| json!({"source":source,"timeoutMs":3000});
        if let Some(known) = self.known {
            let mut missing: HashSet<_> = known
                .into_iter()
                .map(|fp| fp.to_ascii_uppercase())
                .collect();
            for peer in &rows {
                missing.remove(&peer.fingerprint.to_ascii_uppercase());
            }
            for (source, peers) in [("lan", self.lan), ("relay", self.relay)] {
                if missing.is_empty() {
                    break;
                }
                let Some(peers) = peers else {
                    return next(source);
                };
                rows.extend(
                    peers
                        .into_iter()
                        .filter(|p| missing.remove(&p.fingerprint.to_ascii_uppercase())),
                );
            }
        } else {
            let Some(lan) = self.lan else {
                return if self.private_internet {
                    next("both")
                } else {
                    json!({"source":"lan","timeoutMs":-1})
                };
            };
            rows.extend(lan);
            if self.private_internet {
                rows.extend(self.relay.unwrap_or_default());
            }
        }
        json!({"source":"done","peers":distinct(rows),"usedLanFallback":self.relay_failed})
    }
}

fn query(op: i32, bytes: &[u8]) -> Option<Value> {
    Some(match op {
        0 => json!(relay(bytes)?),
        1 => {
            let (peer, id, fp): (Peer, Option<String>, Option<String>) =
                serde_json::from_slice(bytes).ok()?;
            json!(
                fp.is_some_and(|s| hash(&s) && peer.fingerprint.eq_ignore_ascii_case(&s))
                    || id.is_some_and(|s| !s.trim().is_empty()
                        && (peer.host.eq_ignore_ascii_case(&s)
                            || peer.support_id.eq_ignore_ascii_case(&s)))
            )
        }
        2 => {
            let (previous, peers): (Peer, Vec<Peer>) = serde_json::from_slice(bytes).ok()?;
            json!(peers.into_iter().find(|peer| previous.same(peer)))
        }
        3 => serde_json::from_slice::<Scan>(bytes).ok()?.step(),
        4 => resume::step(bytes)?,
        _ => return None,
    })
}

type Emit = extern "system" fn(*const u8, usize) -> i32;
type Sign = extern "system" fn(*const u8, *mut u8, usize) -> i32;
type Cancel = extern "system" fn() -> i32;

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

fn send(value: impl Serialize, emit: Emit) -> i32 {
    let Ok(data) = serde_json::to_vec(&value) else {
        return 0;
    };
    emit(data.as_ptr(), data.len())
}

/// # Safety
/// Caller lends readable UTF-8 bytes and a synchronous reply callback.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_peer_query(
    op: i32,
    data: *const u8,
    len: usize,
    emit: Option<Emit>,
) -> i32 {
    let Some(emit) = emit else { return 0 };
    if data.is_null() || len == 0 || len > isize::MAX as usize {
        return 0;
    }
    let input = unsafe { std::slice::from_raw_parts(data, len) };
    query(op, input).map_or(0, |value| send(value, emit))
}

// The signer receives only validated 64-byte hex nonces from local addresses.
// It never lends a private key, and a failed signature stops this socket.
#[unsafe(no_mangle)]
pub extern "system" fn rd_peer_probe(
    ms: i32,
    cancel: Option<Cancel>,
    sign: Option<Sign>,
    emit: Option<Emit>,
) -> i32 {
    let (Some(cancel), Some(sign), Some(emit)) = (cancel, sign, emit) else {
        return 0;
    };
    let mut peers: Vec<Peer> = Vec::new();
    let run = rd_controller::probe_lan(
        Duration::from_millis(ms as u32 as u64),
        || cancel() != 0,
        |nonce| {
            let mut buf = vec![0; 2048];
            let n = sign(nonce.as_ptr(), buf.as_mut_ptr(), buf.len()) as usize;
            if !(1..=buf.len()).contains(&n) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            buf.truncate(n);
            Ok(buf)
        },
        |row, addr| collect(&mut peers, row, addr),
    );
    match run {
        Ok(()) => send(distinct(peers), emit),
        Err(error) => -error.raw_os_error().unwrap_or(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scan(v: Value) -> Value {
        query(3, &v.to_string().into_bytes()).unwrap()
    }
    #[test]
    fn known_devices_stop_at_first_authenticated_match_and_ignore_other_peers() {
        let fp = "A".repeat(64);
        let mut input =
            json!({"known":[fp],"direct":[],"privateInternet":true,"relayFailed":false});
        assert_eq!(scan(input.clone())["source"], "lan");
        let p = json!({"name":"PC","fingerprint":fp.to_ascii_lowercase(),"port":45832,"host":"192.0.2.1"});
        input["lan"] = json!([p, p]);
        let result = scan(input.clone());
        assert_eq!(result["peers"].as_array().unwrap().len(), 1);
        input["known"] = json!(["B".repeat(64)]);
        assert_eq!(scan(input.clone())["source"], "relay");
        input["relay"] = json!([]);
        input["relayFailed"] = json!(true);
        assert_eq!(scan(input.clone())["peers"], json!([]));
        assert_eq!(scan(input)["usedLanFallback"], true);
    }

    #[test]
    fn verified_lan_address_precedes_duplicate_relay_and_pins_survive_rebinding() {
        let id = "RD-0123-4567-89AB-CDEF";
        let peer = json!({"name":"PC","fingerprint":"A".repeat(64),"host":"bad","port":45832,"supportId":id});
        let address = Ipv4Addr::new(192, 0, 2, 1);
        let lan = Peer::lan(&peer, address).unwrap();
        assert_eq!(lan.host, "192.0.2.1");
        let rows = relay(br#"[{"name":"PC","id":"0123456789abcdef"}]"#).unwrap();
        assert_eq!(rows[0].host, id);
        assert!(!lan.same(&rows[0]));
        let result = scan(
            json!({"direct":[],"privateInternet":true,"lan":[lan],"relay":rows,"relayFailed":false}),
        );
        assert_eq!(result["peers"].as_array().unwrap().len(), 1);
        assert_eq!(result["usedLanFallback"], false);
        assert!(relay(br#"[{"name":"PC","id":"bad"}]"#).is_none());
    }
}
