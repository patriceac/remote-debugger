//! Local routing and wire codecs. Sockets, grant cancellation and OS firewall
//! lifetimes stay with the host. IPv4 values are big-endian wire numbers.
use super::diagnostics::{ip, visit_adapters};
use std::{net::IpAddr, slice};
use windows_sys::Win32::NetworkManagement::{
    IpHelper::GAA_FLAG_SKIP_DNS_SERVER, Ndis::IfOperStatusUp,
};

#[unsafe(no_mangle)]
pub extern "system" fn rd_network_ipv4(ip: u32) -> i32 {
    match ip.to_be_bytes() {
        [10, ..] | [172, 16..=31, ..] | [192, 168, ..] => 1,
        [0 | 127 | 224.., ..]
        | [100, 64..=127, ..]
        | [169, 254, ..]
        | [192, 0, 0 | 2, _]
        | [198, 18 | 19, ..]
        | [198, 51, 100, _]
        | [203, 0, 113, _] => 0,
        _ => 2,
    }
}

fn local_prefix(peer: &[u8], local: IpAddr, bits: u8) -> bool {
    let shared = match (peer.len(), local) {
        (4, IpAddr::V4(addr)) => {
            (u32::from_be_bytes(peer.try_into().unwrap()) ^ u32::from(addr)).leading_zeros()
        }
        (16, IpAddr::V6(addr)) => {
            (u128::from_be_bytes(peer.try_into().unwrap()) ^ u128::from(addr)).leading_zeros()
        }
        _ => return false,
    };
    shared >= u32::from(bits)
}

/// # Safety
/// The caller lends one IPv4 or IPv6 address in network byte order.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_network_on_link(bytes: *const u8, len: i32) -> i32 {
    if bytes.is_null() || !matches!(len, 4 | 16) {
        return 0;
    }
    let peer = unsafe { slice::from_raw_parts(bytes, len as usize) };
    let found = visit_adapters(GAA_FLAG_SKIP_DNS_SERVER, |adapter| {
        if adapter.OperStatus != IfOperStatusUp {
            return Ok(false);
        }
        let mut next = adapter.FirstUnicastAddress;
        // The entire linked list borrows the current adapter snapshot.
        while let Some(a) = unsafe { next.as_ref() } {
            if unsafe { ip(&a.Address) }
                .is_some_and(|local| local_prefix(peer, local, a.OnLinkPrefixLength))
            {
                return Ok(true);
            }
            next = a.Next;
        }
        Ok(false)
    });
    i32::from(found.unwrap_or(false))
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_network_renewal(seconds: i32) -> i32 {
    (seconds / 2).clamp(1, 900)
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_network_retry(failures: i32) -> i32 {
    match failures {
        1 => 2,
        2 => 5,
        3 => 15,
        4 => 30,
        _ => 60,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_network_wan_match(external: u32, remote: u32, observed: u32) -> i32 {
    i32::from(
        rd_network_ipv4(external) == 2
            && external != remote
            && (rd_network_ipv4(observed) != 2 || observed == external),
    )
}

// -1 keeps the current window. Zero and positive delays roll to a fresh window.
#[unsafe(no_mangle)]
pub extern "system" fn rd_network_relay_delay(sent: i32, next: i32, elapsed_ticks: i64) -> i64 {
    if i64::from(sent) + i64::from(next) <= 1024 * 1024 {
        return -1;
    }
    1_000_000 - elapsed_ticks.clamp(0, 1_000_000)
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_network_relay_retry(failures: i32, jitter: f64) -> f64 {
    let seconds = (1 << failures.saturating_sub(1).clamp(0, 9)).min(300);
    f64::from(seconds) * (0.8 + 0.2 * jitter.clamp(0.0, 1.0))
}

/// # Safety
/// The caller lends a UTF-16 string with the given number of code units.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_network_relay_id(
    text: *const u16,
    count: i32,
    expected: i32,
) -> i32 {
    if text.is_null() || count != expected || !matches!(count, 16 | 32) {
        return 0;
    }
    let id = unsafe { slice::from_raw_parts(text, count as usize) };
    i32::from(
        id.iter()
            .all(|&c| u8::try_from(c).is_ok_and(|v| v.is_ascii_hexdigit())),
    )
}

/// # Safety
/// Both UTF-16 strings must remain readable for their respective lengths.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_network_upnp_fault(
    action: *const u16,
    action_len: i32,
    code: *const u16,
    code_len: i32,
) -> i32 {
    if action.is_null() || code.is_null() || !(1..=32).contains(&action_len) || code_len != 3 {
        return 0;
    }
    let action = unsafe { slice::from_raw_parts(action, action_len as usize) };
    let code = unsafe { slice::from_raw_parts(code, 3) };
    if action
        .iter()
        .copied()
        .eq("GetSpecificPortMappingEntry".encode_utf16())
        && code.iter().copied().eq("714".encode_utf16())
    {
        return 714;
    }
    if action.iter().copied().eq("AddPortMapping".encode_utf16())
        && code.iter().copied().eq("718".encode_utf16())
    {
        return 718;
    }
    0
}

fn location(discovery: &[u8]) -> Option<&[u8]> {
    let mut lines = discovery.split(|&v| v == b'\n');
    if !lines
        .next()?
        .get(..13)?
        .eq_ignore_ascii_case(b"HTTP/1.1 200 ")
    {
        return None;
    }
    let line = lines.find(|v| {
        v.get(..9)
            .is_some_and(|k| k.eq_ignore_ascii_case(b"LOCATION:"))
    })?;
    let value = line[9..].trim_ascii();
    (!value.is_empty()).then_some(value)
}

/// # Safety
/// Caller supplies a readable datagram and writable offset for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_network_location(
    data: *const u8,
    size: i32,
    offset: *mut i32,
) -> i32 {
    if data.is_null() || offset.is_null() || !(1..=8192).contains(&size) {
        return 0;
    }
    let packet = unsafe { slice::from_raw_parts(data, size as usize) };
    let Some(value) = location(packet) else {
        return 0;
    };
    unsafe {
        offset.write((value.as_ptr().addr() - data.addr()) as i32);
    }
    value.len() as i32
}
// Both protocols use TCP mappings. PCP keeps one nonce for the entire lease.
fn map_request(
    packet: &mut [u8],
    local: u32,
    port: u16,
    seconds: i32,
    suggested: u32,
    mapped: u16,
    nonce: &[u8],
) -> bool {
    if port == 0 || seconds <= 0 {
        return false;
    }
    match (packet.len(), nonce.len()) {
        (60, 12) => {
            packet.fill(0);
            packet[..2].copy_from_slice(&[2, 1]);
            packet[4..8].copy_from_slice(&seconds.to_be_bytes());
            packet[8..24]
                .copy_from_slice(&std::net::Ipv4Addr::from(local).to_ipv6_mapped().octets());
            packet[24..36].copy_from_slice(nonce);
            packet[36] = 6;
            packet[40..42].copy_from_slice(&port.to_be_bytes());
            packet[42..44].copy_from_slice(&mapped.to_be_bytes());
            packet[44..].copy_from_slice(
                &std::net::Ipv4Addr::from(suggested)
                    .to_ipv6_mapped()
                    .octets(),
            );
        }
        (12, 0) => {
            packet[..4].copy_from_slice(&[0, 2, 0, 0]);
            packet[4..6].copy_from_slice(&port.to_be_bytes());
            packet[6..8].copy_from_slice(&mapped.to_be_bytes());
            packet[8..].copy_from_slice(&seconds.to_be_bytes());
        }
        _ => return false,
    }
    true
}

/// # Safety
/// Caller provides a writable request and a separate readable nonce of the specified sizes.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_network_udp_request(
    packet: *mut u8,
    size: i32,
    local: u32,
    port: u16,
    seconds: i32,
    suggested: u32,
    mapped: u16,
    nonce: *const u8,
    nonce_size: i32,
) -> i32 {
    if packet.is_null() || !matches!(size, 12 | 60) {
        return 0;
    }
    let nonce = match nonce_size {
        0 => &[][..],
        12 if !nonce.is_null() => unsafe { slice::from_raw_parts(nonce, 12) },
        _ => return 0,
    };
    let packet = unsafe { slice::from_raw_parts_mut(packet, size as usize) };
    i32::from(map_request(
        packet, local, port, seconds, suggested, mapped, nonce,
    ))
}

// Positive lifetime for a valid MAP, 1 for a NAT-PMP address, -1 for fallback.
// A malformed or mismatched response must never result in a new lease.
fn reply_seconds(request: &[u8], reply: Option<&[u8]>) -> i32 {
    if request.len() == 60
        && request[42..44] == [0, 0]
        && matches!(reply, None | Some([0, 0x81, 0, 1, ..]))
    {
        return -1;
    }
    let Some(reply) = reply else {
        return 0;
    };
    let (port, time) = match (request, reply) {
        ([0, 0], [0, 0x80, 0, 0, ..]) if reply.len() == 12 => return 1,
        ([0, 2, ..], [0, 0x82, 0, 0, ..])
            if request.len() == 12 && reply.len() == 16 && request[4..6] == reply[8..10] =>
        {
            (10, 12)
        }
        ([2, 1, ..], [2, 0x81, _, 0, ..])
            if request.len() == 60
                && (60..=1100).contains(&reply.len())
                && reply.len().is_multiple_of(4)
                && request[24..36] == reply[24..36]
                && reply[36] == 6
                && request[40..42] == reply[40..42]
                && reply[44..54] == [0; 10]
                && reply[54..56] == [255; 2] =>
        {
            (42, 4)
        }
        _ => return 0,
    };
    if reply[port..port + 2] == [0, 0] {
        return 0;
    }
    i32::from_be_bytes(reply[time..time + 4].try_into().unwrap()).max(0)
}

/// # Safety
/// Both input buffers must remain readable for the supplied lengths. Reply length -1
/// represents an unanswered request and does not dereference the reply pointer.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_network_udp_reply(
    request: *const u8,
    size: i32,
    reply: *const u8,
    length: i32,
) -> i32 {
    if request.is_null() || !matches!(size, 2 | 12 | 60) {
        return 0;
    }
    let request = unsafe { slice::from_raw_parts(request, size as usize) };
    let reply = match length {
        -1 => None,
        1..=1100 if !reply.is_null() => {
            Some(unsafe { slice::from_raw_parts(reply, length as usize) })
        }
        _ => return 0,
    };
    reply_seconds(request, reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses_and_grants() {
        for ip in [0x0a000001, 0xac100000, 0xac1fffff, 0xc0a80101] {
            assert_eq!(rd_network_ipv4(ip), 1);
        }
        for ip in [
            0,
            0x7f000001,
            0x64400000,
            0x647fffff,
            0xa9fe0101,
            0xc0000001,
            0xc0000201,
            0xc6120000,
            0xc613ffff,
            0xc6336401,
            0xcb007101,
            0xe0000000,
            u32::MAX,
        ] {
            assert_eq!(rd_network_ipv4(ip), 0);
        }
        let external = 0x08080808;
        let peer = 0x01010101;
        assert_eq!(rd_network_wan_match(external, peer, external), 1);
        assert_eq!(rd_network_wan_match(external, peer, 0), 1);
        assert_eq!(rd_network_wan_match(external, peer, peer), 0);
        assert_eq!(rd_network_wan_match(peer, peer, 0), 0);
        assert_eq!(rd_network_wan_match(0x0a000001, peer, 0), 0);
        assert!(local_prefix(
            &[192, 168, 1, 1],
            [192, 168, 1, 254].into(),
            24
        ));
        assert!(!local_prefix(
            &[192, 168, 1, 1],
            [192, 168, 2, 1].into(),
            24
        ));
        assert!(!local_prefix(
            &[192, 168, 1, 1],
            [192, 168, 1, 1].into(),
            255
        ));
        let v6 = "2001:db8::1".parse().unwrap();
        let other = "2001:db8:0:0:8000::"
            .parse::<std::net::Ipv6Addr>()
            .unwrap()
            .octets();
        assert!(local_prefix(&other, v6, 64));
        assert!(!local_prefix(&other, v6, 65));
        assert!(!local_prefix(&[192, 168, 1, 1], v6, 0));
    }
    #[test]
    fn bounded_schedules() {
        for (failures, delay) in [(1, 2), (2, 5), (3, 15), (4, 30), (5, 60), (i32::MAX, 60)] {
            assert_eq!(rd_network_retry(failures), delay);
        }
        for (grant, delay) in [(0, 1), (1, 1), (120, 60), (1800, 900), (i32::MAX, 900)] {
            assert_eq!(rd_network_renewal(grant), delay);
        }
        assert_eq!(rd_network_relay_retry(i32::MIN, -1.0), 0.8);
        assert_eq!(rd_network_relay_retry(4, 1.0), 8.0);
        assert_eq!(rd_network_relay_retry(i32::MAX, 2.0), 300.0);
        assert_eq!(rd_network_relay_delay(1_048_575, 1, 100), -1);
        assert_eq!(rd_network_relay_delay(1_048_576, 1, 100), 999_900);
        assert_eq!(rd_network_relay_delay(1_048_576, 1, 1_000_001), 0);
    }
    #[test]
    fn relay_ids_and_soap_faults_are_exact() {
        let valid: Vec<_> = "0123456789ABCDEF".encode_utf16().collect();
        assert_eq!(unsafe { rd_network_relay_id(valid.as_ptr(), 16, 16) }, 1);
        assert_eq!(unsafe { rd_network_relay_id(valid.as_ptr(), 16, 32) }, 0);
        let mut bad = valid;
        bad[1] = 0x141;
        assert_eq!(unsafe { rd_network_relay_id(bad.as_ptr(), 16, 16) }, 0);
        let fault = |action: &str, code: &str| {
            let a: Vec<_> = action.encode_utf16().collect();
            let c: Vec<_> = code.encode_utf16().collect();
            unsafe { rd_network_upnp_fault(a.as_ptr(), a.len() as i32, c.as_ptr(), c.len() as i32) }
        };
        assert_eq!(fault("GetSpecificPortMappingEntry", "714"), 714);
        assert_eq!(fault("AddPortMapping", "718"), 718);
        assert_eq!(fault("GetSpecificPortMappingEntry", "0714"), 0);
        assert_eq!(fault("AddPortMapping", "714"), 0);
    }
    #[test]
    fn discovery_bounds() {
        let packet = b"http/1.1 200 OK\r\nLocation:  http://192.168.1.1/a \r\n\r\n";
        let mut start = 0;
        let size = unsafe { rd_network_location(packet.as_ptr(), packet.len() as i32, &mut start) };
        assert_eq!(
            &packet[start as usize..(start + size) as usize],
            b"http://192.168.1.1/a"
        );
        assert!(location(b"HTTP/1.1 302 Redirect\r\nLOCATION: http://192.168.1.1/a").is_none());
        let oversized = [0; 8193];
        assert_eq!(
            unsafe { rd_network_location(oversized.as_ptr(), 8193, &mut start) },
            0
        );
    }
    #[test]
    fn pcp_correlates_and_never_falls_back_on_renewal() {
        let mut req = [0; 60];
        assert!(map_request(
            &mut req, 0xc0a80101, 45832, 120, 0, 0, &[77; 12]
        ));
        assert_eq!(&req[18..24], &[255, 255, 192, 168, 1, 1]);
        assert_eq!(reply_seconds(&req, None), -1);
        assert_eq!(reply_seconds(&req, Some(&[0, 0x81, 0, 1])), -1);
        assert_eq!(reply_seconds(&req, Some(&[])), 0);
        let mut ok = req;
        ok[1] = 0x81;
        ok[42..44].copy_from_slice(&50000_u16.to_be_bytes());
        ok[56..].copy_from_slice(&[203, 0, 113, 1]);
        assert_eq!(reply_seconds(&req, Some(&ok)), 120);
        for i in [0, 1, 3, 24, 35, 36, 40, 41, 44, 54] {
            let mut bad = ok;
            bad[i] ^= 1;
            assert_eq!(reply_seconds(&req, Some(&bad)), 0);
        }
        assert_eq!(reply_seconds(&req, Some(&ok[..59])), 0);
        assert!(map_request(
            &mut req, 0xc0a80101, 45832, 120, 0xcb007101, 50000, &[77; 12]
        ));
        assert_eq!(reply_seconds(&req, None), 0);
        assert_eq!(reply_seconds(&req, Some(&[0, 0x81, 0, 1])), 0);
    }
    #[test]
    fn pmp_requires_exact_length_and_port() {
        let mut req = [0; 12];
        assert!(map_request(&mut req, 0, 45832, 120, 0, 50000, &[]));
        assert_eq!(req, [0, 2, 0, 0, 179, 8, 195, 80, 0, 0, 0, 120]);
        let address = [0, 0x80, 0, 0, 0, 0, 0, 0, 203, 0, 113, 2];
        assert_eq!(reply_seconds(&[0, 0], Some(&address)), 1);
        assert_eq!(reply_seconds(&[0, 0], Some(&address[..11])), 0);
        let mut ok = [0, 0x82, 0, 0, 0, 0, 0, 0, 179, 8, 195, 80, 0, 0, 0, 90];
        assert_eq!(reply_seconds(&req, Some(&ok)), 90);
        assert_eq!(reply_seconds(&req, Some(&ok[..15])), 0);
        ok[9] ^= 1;
        assert_eq!(reply_seconds(&req, Some(&ok)), 0);
    }
}
