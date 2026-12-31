//! A paired receiver may know a LAN address that discovery missed or have a
//! temporary WAN lease. Neither is trusted as an identity or written to disk.
use super::{Route, RouteCooldown, interfaces, lan_address, wire};
use futures_util::{StreamExt, stream};
use if_addrs::Ifv4Addr;
use serde_json::Value;
use std::{io, net::Ipv4Addr, time::Duration};
use tokio::time::{Instant, timeout};

type Endpoint = (String, u16);

fn endpoint(value: &Value) -> Option<(Ipv4Addr, u16)> {
    let ip = value["host"].as_str()?.parse().ok()?;
    let port = u16::try_from(value["port"].as_u64()?).ok()?;
    (port != 0).then_some((ip, port))
}

// Keep this aligned with AutomaticWan.IsPublic and rd_network_ipv4.
fn public(ip: Ipv4Addr) -> bool {
    !ip.is_private()
        && !ip.is_documentation()
        && !ip.is_link_local()
        && !matches!(
            ip.octets(),
            [0 | 127 | 224.., ..] | [100, 64..=127, ..] | [192, 0, 0, _] | [198, 18 | 19, ..]
        )
}

fn offered(data: &Value, adapters: &[Ifv4Addr], wan: bool) -> (Vec<Endpoint>, Option<Endpoint>) {
    let mut lan = Vec::new();
    for (ip, port) in data["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(endpoint)
    {
        if lan_address(ip, adapters) && !adapters.iter().any(|a| a.broadcast == Some(ip)) {
            let key = (ip.to_string(), port);
            if !lan.contains(&key) {
                lan.push(key);
                if lan.len() == 16 {
                    break;
                }
            }
        }
    }
    let mapped = endpoint(&data["wan"])
        .filter(|(ip, _)| {
            wan && public(*ip)
                && !lan_address(*ip, adapters)
                && !adapters.iter().any(|a| a.ip == *ip)
        })
        .map(|(ip, port)| (ip.to_string(), port));
    (lan, mapped)
}

async fn prefer_lan<F: Future<Output = Option<Endpoint>>>(
    lan: Vec<Endpoint>,
    mapped: Option<Endpoint>,
    probe: impl Fn(Endpoint) -> F,
) -> (Option<Endpoint>, Option<Endpoint>) {
    let mut probes = stream::iter(lan).map(&probe).buffer_unordered(16);
    while let Some(result) = probes.next().await {
        if result.is_some() {
            return (result, None);
        }
    }
    (
        None,
        match mapped {
            Some(key) => probe(key).await,
            None => None,
        },
    )
}

impl RouteCooldown {
    pub(super) fn advertised_due(&mut self, now: Instant) -> bool {
        if self.next_advertised.is_some_and(|at| at > now) {
            return false;
        }
        self.next_advertised = Some(now + Duration::from_secs(60));
        true
    }
}

impl Route {
    // CLI grants may remember a successfully probed LAN endpoint. A temporary
    // WAN mapping belongs to the current process and must never be serialized.
    pub async fn prefer_persistent_lan(
        &self,
        data: &Value,
        status: &wire::Request<'_>,
    ) -> io::Result<Option<Endpoint>> {
        self.prefer_candidates(data, status, false).await?;
        Ok(self
            .cooldown
            .lock()
            .map_err(|_| super::denied())?
            .nearby
            .clone())
    }

    pub fn advertised_due(&self) -> bool {
        let Ok(adapters) = interfaces() else {
            return false;
        };
        let Ok(mut state) = self.cooldown.lock() else {
            return false;
        };
        let now = Instant::now();
        state.refresh(adapters.iter().map(|a| (a.ip, a.prefixlen)).collect(), now);
        state.advertised_due(now)
    }

    pub async fn prefer_candidates(
        &self,
        data: &Value,
        status: &wire::Request<'_>,
        wan: bool,
    ) -> io::Result<()> {
        let adapters = interfaces()?;
        let (lan, mapped) = offered(data, &adapters, wan);
        // The TLS handshake verifies the selected receiver's certificate and
        // current membership before sending the existing session's status.
        let probe = |key: Endpoint| async move {
            let connect = async {
                let mut client = self.tcp(&key.0, key.1).await?;
                wire::send(&mut client, status).await?;
                wire::reply(&mut client, &status.id).await
            };
            timeout(Duration::from_secs(2), connect)
                .await
                .is_ok_and(|r| r.is_ok())
                .then_some(key)
        };
        let (nearby, temporary) = prefer_lan(lan, mapped, probe).await;
        let mut state = self.cooldown.lock().map_err(|_| super::denied())?;
        let mut network = adapters
            .iter()
            .map(|a| (a.ip, a.prefixlen))
            .collect::<Vec<_>>();
        network.sort_unstable();
        if state.network == network {
            if let Some(key) = nearby {
                state.failed.remove(&key);
                state.nearby = Some(key);
            }
            if let Some(key) = &temporary {
                state.failed.remove(key);
            }
            if wan {
                state.temporary = temporary;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn prefer_verified_lan_then_mapped_wan_then_fall_back_to_relay() {
        let local = ("192.168.1.2".to_owned(), 45832);
        let wan = ("8.8.8.8".to_owned(), 50842);
        for expected in [Some(local.clone()), Some(wan.clone()), None] {
            let (nearby, mapped) = prefer_lan(vec![local.clone()], Some(wan.clone()), |key| {
                if expected.as_ref() == Some(&local) {
                    assert_ne!(key, wan);
                }
                std::future::ready((expected.as_ref() == Some(&key)).then_some(key))
            })
            .await;
            assert_eq!(nearby.or(mapped), expected);
        }
    }

    #[test]
    fn only_on_link_addresses_and_explicit_public_mappings_are_offered() {
        let adapters = [Ifv4Addr {
            ip: Ipv4Addr::new(192, 168, 1, 1),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            prefixlen: 24,
            broadcast: Some(Ipv4Addr::new(192, 168, 1, 255)),
        }];
        let mut data = json!({
            "candidates": (["192.168.1.1","192.168.1.2","192.168.1.2","192.168.1.255",
                "127.0.0.1","192.168.2.1","host.example","8.8.8.8"].map(|host| json!({"host":host,"port":45832}))),
            "wan":{"host":"8.8.8.8","port":50842},
        });
        let (lan, mapped) = offered(&data, &adapters, true);
        assert_eq!(lan, vec![("192.168.1.2".into(), 45832)]);
        assert_eq!(mapped, Some(("8.8.8.8".into(), 50842)));
        assert!(offered(&data, &adapters, false).1.is_none());
        for host in [
            "192.168.1.2",
            "10.0.0.1",
            "203.0.113.8",
            "100.64.1.2",
            "224.1.2.3",
            "::1",
        ] {
            data["wan"]["host"] = json!(host);
            assert!(offered(&data, &adapters, true).1.is_none());
        }
    }
}
