//! A paired receiver may know a LAN address that discovery missed or have a
//! temporary WAN lease. Neither is trusted as an identity or written to disk.
use super::{Route, RouteCooldown, interfaces, lan_address, wire};
use crate::automatic_wan_enabled;
use futures_util::{StreamExt, stream};
use if_addrs::Ifv4Addr;
use serde_json::Value;
use std::{io, net::Ipv4Addr, path::Path, time::Duration};
use tokio::time::{Instant, timeout};

type Endpoint = (String, u16);

fn endpoint(value: &Value) -> Option<(Ipv4Addr, u16)> {
    let ip = value["host"].as_str()?.parse().ok()?;
    let port = u16::try_from(value["port"].as_u64()?).ok()?;
    (port != 0).then_some((ip, port))
}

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

async fn prefer_lan<F: Future<Output = io::Result<Option<Endpoint>>>>(
    lan: Vec<Endpoint>,
    mapped: Option<Endpoint>,
    probe: impl Fn(Endpoint, bool) -> F,
) -> io::Result<(Option<Endpoint>, Option<Endpoint>)> {
    let mut probes = stream::iter(lan)
        .map(|key| probe(key, false))
        .buffer_unordered(16);
    while let Some(result) = probes.next().await {
        if let Some(key) = result? {
            return Ok((Some(key), None));
        }
    }
    Ok((
        None,
        match mapped {
            Some(key) => probe(key, true).await?,
            None => None,
        },
    ))
}

impl RouteCooldown {
    pub(super) fn temporary_wan(&mut self, root: &Path) -> Option<&Endpoint> {
        if self.temporary.is_some() && !automatic_wan_enabled(root) {
            self.temporary = None;
        }
        self.temporary.as_ref()
    }

    pub(super) fn advertised_due(&mut self, now: Instant) -> bool {
        if self.next_advertised.is_some_and(|at| at > now) {
            return false;
        }
        self.next_advertised = Some(now + Duration::from_secs(60));
        true
    }
}

impl Route {
    pub fn automatic_wan_enabled(&self) -> bool {
        !self.peer.support_id.is_empty() && automatic_wan_enabled(&self.network.profile.root)
    }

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
        self.require().await?;
        let adapters = interfaces()?;
        let (mut lan, mut mapped) = offered(data, &adapters, wan && self.automatic_wan_enabled());
        let mut network = adapters
            .iter()
            .map(|a| (a.ip, a.prefixlen))
            .collect::<Vec<_>>();
        network.sort_unstable();
        {
            let state = self.cooldown.lock().map_err(|_| super::denied())?;
            if state.network != network {
                return Ok(());
            }
            // A peer may advertise the same failed address on every probe.
            lan.retain(|key| !state.failed.contains_key(key));
            mapped = mapped.filter(|key| !state.failed.contains_key(key));
        }
        let observed = &network;
        // The TLS handshake verifies the selected receiver's certificate and
        // current membership before sending the existing session's status.
        let probe = |key: Endpoint, public_offer: bool| async move {
            if public_offer && !self.automatic_wan_enabled() {
                return Ok(None);
            }
            let connect = async {
                let mut client = self.tcp(&key.0, key.1).await?;
                wire::send(&mut client, status).await?;
                wire::reply(&mut client, &status.id).await
            };
            match timeout(Duration::from_secs(2), connect).await {
                Ok(Ok(_)) => Ok(Some(key)),
                Ok(Err(e))
                    if e.kind() == io::ErrorKind::PermissionDenied
                        || matches!(
                            wire::remote_error_code(&e),
                            Some("session_ended" | "device_shutting_down")
                        ) =>
                {
                    Err(e)
                }
                _ => {
                    let mut state = self.cooldown.lock().map_err(|_| super::denied())?;
                    if &state.network == observed {
                        state.fail(key.0, key.1, Instant::now());
                    }
                    Ok(None)
                }
            }
        };
        let (nearby, temporary) = prefer_lan(lan, mapped, probe).await?;
        let mut state = self.cooldown.lock().map_err(|_| super::denied())?;
        if state.network == network {
            if let Some(key) = nearby {
                state.failed.remove(&key);
                state.nearby = Some(key);
            }
            if let Some(key) = &temporary {
                state.failed.remove(key);
            }
            if wan {
                state.temporary = temporary.filter(|_| self.automatic_wan_enabled());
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
            let (nearby, mapped) =
                prefer_lan(vec![local.clone()], Some(wan.clone()), |key, public| {
                    assert_eq!(public, key == wan);
                    if expected.as_ref() == Some(&local) {
                        assert_ne!(key, wan);
                    }
                    std::future::ready(Ok((expected.as_ref() == Some(&key)).then_some(key)))
                })
                .await
                .unwrap();
            assert_eq!(nearby.or(mapped), expected);
        }
        let denied = prefer_lan(vec![local.clone()], Some(wan), |key, _| {
            assert_eq!(key, local, "access denial must stop fallback");
            std::future::ready(Err(io::ErrorKind::PermissionDenied.into()))
        })
        .await
        .unwrap_err();
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn disabling_automatic_wan_drops_a_cached_offer_without_changing_lan() -> io::Result<()> {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root)?;
        let marker = root.join("automatic-wan.disabled");
        let mut state = RouteCooldown {
            temporary: Some(("203.0.113.1".into(), 50842)),
            nearby: Some(("192.168.1.2".into(), 45832)),
            ..Default::default()
        };
        assert!(state.temporary_wan(&root).is_some());
        std::fs::write(&marker, [])?;
        assert!(!automatic_wan_enabled(&root));
        assert!(state.temporary_wan(&root).is_none());
        assert!(state.nearby.is_some());
        std::fs::remove_file(marker)?;
        assert!(automatic_wan_enabled(&root));
        assert!(state.temporary_wan(&root).is_none());
        std::fs::remove_dir(root)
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
        let reverse = json!({"reverse":{"host":"8.8.8.8","controller":"1.1.1.1","port":50842}});
        assert_eq!(offered(&reverse, &adapters, true), (Vec::new(), None));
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
