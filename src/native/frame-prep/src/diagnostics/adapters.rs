//! Read the current machine's adapter snapshot. No socket, discovery packet,
//! gateway request or router configuration is needed to advertise local routes.
use super::{Current, check, ip, visit_adapters, wide};
use serde_json::{Value, json};
use std::{
    io,
    net::{IpAddr, Ipv4Addr},
};
use windows_sys::Win32::{
    Foundation::ERROR_CANCELLED,
    NetworkManagement::{
        IpHelper::{GAA_FLAG_INCLUDE_GATEWAYS, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211},
        Ndis::IfOperStatusUp,
    },
};

fn error(code: u32) -> io::Error {
    if code == ERROR_CANCELLED {
        io::ErrorKind::Interrupted.into()
    } else {
        io::Error::from_raw_os_error(code as i32)
    }
}

fn advertise(addresses: &mut Vec<Ipv4Addr>, ip: Ipv4Addr) {
    if !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_broadcast()
        && !addresses.contains(&ip)
        && addresses.len() < 16
    {
        addresses.push(ip);
    }
}

pub(crate) fn candidates(port: u16, current: Current) -> io::Result<Value> {
    let mut addresses = Vec::new();
    visit_adapters(0, |adapter| {
        check(current)?;
        if adapter.OperStatus != IfOperStatusUp {
            return Ok(false);
        }
        let mut next = adapter.FirstUnicastAddress;
        // The linked list is borrowed from the current adapter snapshot.
        while let Some(row) = unsafe { next.as_ref() } {
            if let Some(IpAddr::V4(addr)) = unsafe { ip(&row.Address) } {
                advertise(&mut addresses, addr);
            }
            next = row.Next;
        }
        Ok(addresses.len() == 16)
    })
    .map_err(error)?;
    let candidates: Vec<_> = addresses
        .into_iter()
        .map(|host| json!({"host":host,"port":port}))
        .collect();
    Ok(json!({"candidates":candidates,"wan":null}))
}

pub(crate) fn wake(current: Current) -> io::Result<Value> {
    let mut rows = Vec::new();
    // All pointers below borrow the snapshot for this callback only.
    visit_adapters(GAA_FLAG_INCLUDE_GATEWAYS, |adapter| unsafe {
        check(current)?;
        let mac = &adapter.PhysicalAddress[..6];
        if adapter.OperStatus != IfOperStatusUp
            || !matches!(adapter.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
            || adapter.PhysicalAddressLength != 6 || mac[0] & 1 != 0 || mac == [0; 6] {
            return Ok(false);
        }
        let name = wide(adapter.FriendlyName);
        let mac = mac.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
        let mut gateway = adapter.FirstGatewayAddress;
        while let Some(g) = gateway.as_ref() {
            if matches!(ip(&g.Address), Some(IpAddr::V4(_))) { break; }
            gateway = g.Next;
        }
        let mut addr = adapter.FirstUnicastAddress;
        while let Some(a) = addr.as_ref() {
            if let Some(IpAddr::V4(address)) = ip(&a.Address)
                && (1..31).contains(&a.OnLinkPrefixLength) {
                let broadcast = address | Ipv4Addr::from(u32::MAX >> a.OnLinkPrefixLength);
                rows.push((gateway.is_null(), adapter.IfType != IF_TYPE_ETHERNET_CSMACD,
                    json!({"name":name, "macAddress":mac, "address":address, "broadcast":broadcast})));
            }
            addr = a.Next;
        }
        Ok(false)
    }).map_err(error)?;
    rows.sort_by_key(|row| (row.0, row.1));
    let adapters = rows
        .into_iter()
        .take(32)
        .map(|row| row.2)
        .collect::<Vec<_>>();
    Ok(json!({"wakeAdapters":adapters}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_distinct_bound_unicast_addresses_are_advertised() {
        let mut addresses = Vec::new();
        for ip in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(224, 0, 0, 1),
        ] {
            advertise(&mut addresses, ip);
        }
        assert!(addresses.is_empty());
        for i in 1..30 {
            let ip = Ipv4Addr::new(192, 168, 0, i);
            advertise(&mut addresses, ip);
            advertise(&mut addresses, ip);
        }
        assert_eq!(addresses.len(), 16);
        assert_eq!(addresses[15], Ipv4Addr::new(192, 168, 0, 16));
    }
}
