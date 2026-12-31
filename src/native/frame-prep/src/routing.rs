//! Windows controller routes. The host lends endpoint metadata only. Grants,
//! authenticated streams and pending socket operations never cross this ABI.
use crate::network::{rd_network_ipv4, rd_network_on_link, rd_network_retry};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr};

mod relay;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Endpoint {
    host: String,
    port: i32,
}

fn lan(host: &str) -> bool {
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    if ip.is_loopback() {
        return true;
    }
    let octets: &[u8] = match ip {
        IpAddr::V4(v) => &v.octets(),
        IpAddr::V6(v) => &v.octets(),
    };
    // SAFETY: the address bytes are borrowed for this call only.
    unsafe { rd_network_on_link(octets.as_ptr(), octets.len() as i32) == 1 }
}

fn public(host: &str) -> Option<Ipv4Addr> {
    host.parse::<Ipv4Addr>()
        .ok()
        .filter(|ip| rd_network_ipv4(u32::from(*ip)) == 2)
}

fn phone_offer(data: &Value) -> Option<Value> {
    let offer = &data["reverse"];
    let phone = public(offer["host"].as_str()?)?;
    let controller = public(offer["controller"].as_str()?)?;
    (phone != controller).then(|| json!({"phone":phone,"controller":controller}))
}

fn nearby(values: impl Iterator<Item = Endpoint>) -> Vec<Endpoint> {
    let mut list = Vec::<Endpoint>::new();
    for ep in values {
        if (1..=65535).contains(&ep.port)
            && lan(&ep.host)
            && !list
                .iter()
                .any(|e| e.port == ep.port && e.host.eq_ignore_ascii_case(&ep.host))
        {
            list.push(ep);
            if list.len() == 16 {
                break;
            }
        }
    }
    list
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Route {
    direct: Option<Endpoint>,
    wan: Option<Endpoint>,
    mapped: Option<Endpoint>,
    relay: bool,
    android: bool,
    paired: bool,
    phone: bool,
}

impl Route {
    fn preferred(&self) -> Vec<&Endpoint> {
        let mut endpoints = Vec::new();
        if let Some(ep) = &self.direct
            && lan(&ep.host)
        {
            endpoints.push(ep);
        }
        if let Some(wan) = &self.wan
            && !endpoints.contains(&wan)
        {
            endpoints.push(wan);
        }
        if let Some(mapped) = &self.mapped
            && Some(mapped) != self.wan.as_ref()
        {
            endpoints.push(mapped);
        }
        endpoints
    }

    fn attempts(
        &self,
        state: &Book,
        primary: &Endpoint,
        direct_only: bool,
        allow_phone: bool,
    ) -> Value {
        let mut attempts = Vec::new();
        let direct = |kind: &str, ep: &Endpoint, ms: i32| {
            json!({"kind":kind,"endpoint":ep,
            "timeout":ms, "name": if lan(&ep.host) {"Direct LAN"} else {"Direct WAN"}})
        };
        if direct_only {
            // Automatic updates may try a configured WAN host, never the relay.
            let first = self.direct.as_ref().or_else(|| {
                (!self.relay && !primary.host.trim().to_ascii_uppercase().starts_with("RD-"))
                    .then_some(primary)
            });
            if let Some(ep) = first {
                attempts.push(direct("exclusive", ep, 2000));
            }
            if let Some(ep) = &self.wan
                && Some(ep) != first
            {
                attempts.push(direct("exclusive", ep, 2000));
            }
        } else if self.relay {
            for ep in self.preferred() {
                if !state.cooling(ep) {
                    attempts.push(direct("direct", ep, 2000));
                }
            }
            if self.phone && allow_phone {
                attempts.push(json!({"kind":"phone","name":"Direct WAN"}));
            }
            attempts.push(json!({"kind":"relay","name":"Relay"}));
        } else {
            attempts.push(direct("primary", primary, 0));
        }
        Value::Array(attempts)
    }

    fn probes(
        &self,
        book: &Book,
        candidates: Vec<Endpoint>,
        wan: bool,
        callback: bool,
        retry: bool,
    ) -> Value {
        let mut groups = [nearby(candidates.into_iter()), Vec::new(), Vec::new()];
        if wan {
            for (index, ep) in [(1, &self.wan), (2, &self.mapped)] {
                if let Some(ep) = ep
                    && (1..=65535).contains(&ep.port)
                    && !groups.iter().any(|group| group.contains(ep))
                {
                    groups[if lan(&ep.host) { 0 } else { index }].push(ep.clone());
                }
            }
        }
        let callback = callback && wan && self.android && self.paired;
        Value::Array(
            groups
                .into_iter()
                .enumerate()
                .filter_map(|(index, mut group)| {
                    group.retain(|e| retry || !book.cooling(e));
                    let timeout = match (callback, index, retry) {
                        (true, 0, _) => 500,
                        (true, _, _) => 800,
                        (_, _, true) => 5000,
                        _ => 2000,
                    };
                    (!group.is_empty())
                        .then(|| json!({"index":index,"timeout":timeout,"endpoints":group}))
                })
                .collect(),
        )
    }
}

// One opaque snapshot per controller. It is returned to the caller rather
// than retaining a process-wide registry or a handle that could outlive a DLL.
#[derive(Default, Deserialize, Serialize)]
struct Book {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay: Option<relay::State>,
    due: i64,
    version: i32,
    busy: bool,
    failures: i32,
    failed: Vec<(Endpoint, i64)>,
}

impl Book {
    fn cooling(&self, ep: &Endpoint) -> bool {
        self.failed.iter().any(|(e, _)| e == ep)
    }
    fn record(&mut self, ep: Endpoint, ok: bool, now: i64) {
        self.failed.retain(|(e, _)| e != &ep);
        if !ok {
            self.failed.push((ep, now.saturating_add(120_000)));
        }
    }
    fn step(&mut self, now: i64, command: Command) -> Value {
        self.failed.retain(|(_, until)| *until > now);
        match command {
            Command::Relay { event } => return self.relay.get_or_insert_default().step(now, event),
            Command::Discovered { version } => {
                self.version = version;
                self.due = now.saturating_add(60_000);
            }
            Command::Refresh { version, route } => {
                let changed = version != self.version;
                if self.busy || (!changed && now < self.due) {
                    return json!(0);
                }
                self.version = version;
                self.due = now.saturating_add(60_000);
                if changed {
                    self.failed.clear();
                } else if route.phone || route.direct.as_ref().is_some_and(|e| lan(&e.host)) {
                    return json!(0);
                }
                self.busy = true;
                return json!(if route.android { 14000 } else { 5000 });
            }
            Command::Finish => self.busy = false,
            Command::Lost => self.due = 0,
            Command::Phone { ok } => {
                if ok {
                    self.failures = 0;
                } else {
                    self.failures = self.failures.saturating_add(1);
                    self.due =
                        now.saturating_add(i64::from(rd_network_retry(self.failures)) * 1000);
                }
            }
            Command::Preferred { route } => return json!(route.preferred()),
            Command::Open {
                route,
                primary,
                exclusive,
                phone,
            } => return route.attempts(self, &primary, exclusive, phone),
            Command::Probe {
                route,
                candidates,
                wan,
                callback,
                retry,
            } => return route.probes(self, candidates, wan, callback, retry),
            Command::Result { endpoints, success } => {
                let mut preferred = None;
                for (ep, ok) in endpoints.into_iter().zip(success) {
                    if ok && preferred.is_none() {
                        preferred = Some(ep.clone());
                    }
                    if !ok || preferred.as_ref() == Some(&ep) {
                        self.record(ep, ok, now);
                    }
                }
                return json!(preferred);
            }
            Command::Record { endpoint, ok } => self.record(endpoint, ok, now),
            Command::Offers {
                data,
                wan,
                phone,
                route,
            } => {
                let candidates = nearby(
                    data["candidates"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|ep| serde_json::from_value(ep.clone()).ok()),
                );
                let mut mapped = route.mapped;
                if wan {
                    let offered = serde_json::from_value::<Endpoint>(data["wan"].clone())
                        .ok()
                        .filter(|ep| {
                            (1..=65535).contains(&ep.port)
                                && public(&ep.host).is_some()
                                && !lan(&ep.host)
                        });
                    if let Some(endpoint) = offered {
                        if mapped.as_ref() != Some(&endpoint) {
                            self.record(endpoint.clone(), true, now);
                        }
                        mapped = Some(endpoint);
                    } else if route.direct.is_none() {
                        mapped = None;
                    }
                }
                let reverse = if phone && route.android && !route.phone {
                    phone_offer(&data)
                } else {
                    None
                };
                return json!({"candidates":candidates,"mapped":mapped,"reverse":reverse});
            }
            Command::Rebind {
                route,
                fingerprint,
                peers,
            } => {
                let peer = peers
                    .into_iter()
                    .find(|p| p.fingerprint.eq_ignore_ascii_case(&fingerprint));
                let action = match (peer.is_some(), route.relay, route.paired) {
                    (true, false, _) => "primary",
                    (true, true, false) => "direct",
                    (true, true, true) => "probe",
                    (false, true, true) => "offers",
                    _ => "none",
                };
                return json!({"action":action,"endpoint":peer.map(|p|p.endpoint)});
            }
        }
        Value::Null
    }
}

#[derive(Deserialize)]
struct Peer {
    fingerprint: String,
    #[serde(flatten)]
    endpoint: Endpoint,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Command {
    Relay {
        event: relay::Event,
    },
    Discovered {
        version: i32,
    },
    Refresh {
        version: i32,
        route: Route,
    },
    Finish,
    Lost,
    Phone {
        ok: bool,
    },
    Preferred {
        route: Route,
    },
    Open {
        route: Route,
        primary: Endpoint,
        exclusive: bool,
        phone: bool,
    },
    Probe {
        route: Route,
        candidates: Vec<Endpoint>,
        wan: bool,
        callback: bool,
        retry: bool,
    },
    Result {
        endpoints: Vec<Endpoint>,
        success: Vec<bool>,
    },
    Record {
        endpoint: Endpoint,
        ok: bool,
    },
    Offers {
        route: Route,
        data: Value,
        wan: bool,
        phone: bool,
    },
    Rebind {
        route: Route,
        fingerprint: String,
        peers: Vec<Peer>,
    },
}

#[derive(Deserialize)]
struct Input {
    book: Option<Book>,
    now: i64,
    command: Command,
}

/// # Safety
/// Caller lends disjoint request and output buffers until return.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_route_step(
    input: *const u8,
    len: usize,
    output: *mut u8,
    capacity: usize,
) -> i32 {
    if input.is_null() || output.is_null() || !(1..=16 * 1024 * 1024).contains(&len) {
        return -1;
    }
    let Ok(Input { book, now, command }) =
        serde_json::from_slice(unsafe { std::slice::from_raw_parts(input, len) })
    else {
        return -1;
    };
    let mut book = book.unwrap_or_default();
    let result = book.step(now, command);
    let Ok(bytes) = serde_json::to_vec(&(book, result)) else {
        return -1;
    };
    if bytes.len() > capacity {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
    bytes.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    fn endpoint(host: &str) -> Endpoint {
        Endpoint {
            host: host.to_owned(),
            port: 45832,
        }
    }
    #[test]
    fn exclusive_update_never_uses_relay_and_recovers_lan_before_wan() {
        let lan = endpoint("127.0.0.1");
        let route = Route {
            direct: Some(lan.clone()),
            wan: Some(endpoint("wan.example")),
            relay: true,
            ..Default::default()
        };
        let mut book = Book::default();
        book.record(lan.clone(), false, 0);
        let primary = endpoint("RD-Test");
        let exclusive = route.attempts(&book, &primary, true, false);
        assert_eq!(exclusive[0]["endpoint"]["host"], lan.host);
        assert_eq!(exclusive[1]["kind"], "exclusive");
        assert_eq!(exclusive.as_array().unwrap().len(), 2);
        let normal = route.attempts(&book, &primary, false, false);
        assert_eq!(normal[0]["endpoint"]["host"], "wan.example");
        assert_eq!(normal[1]["kind"], "relay");
        let refresh = || Command::Refresh {
            version: 1,
            route: Route::default(),
        };
        assert_eq!(book.step(1, refresh()), 5000);
        assert!(!book.cooling(&lan));
        assert_eq!(book.step(2, refresh()), 0);
        book.step(3, Command::Finish);
        assert_eq!(book.step(60001, refresh()), 5000);
    }
    #[test]
    fn phone_probe_preserves_lane_order_and_matches_only_allowed_hosts() {
        let route = Route {
            android: true,
            paired: true,
            wan: Some(endpoint("wan.example")),
            ..Default::default()
        };
        let groups = route.probes(
            &Book::default(),
            vec![
                endpoint("bogus.example"),
                endpoint("127.0.0.1"),
                endpoint("127.0.0.1"),
            ],
            true,
            true,
            false,
        );
        assert_eq!(groups[0]["timeout"], 500);
        assert_eq!(groups[0]["endpoints"].as_array().unwrap().len(), 1);
        assert_eq!(groups[1]["timeout"], 800);
        assert!(
            phone_offer(&json!({"reverse":{"host":"8.8.8.8","controller":"8.8.8.8"}})).is_none()
        );
    }
}
