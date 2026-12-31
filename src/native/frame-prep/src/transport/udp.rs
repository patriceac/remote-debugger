//! IPv4 discovery, router requests and locally authorized wake packets.
use super::{Reply, next_id};
use crate::{
    diagnostics::{ip, visit_adapters, wide},
    network::rd_network_ipv4,
};
use serde_json::json;
use socket2::SockRef;
use std::{
    collections::HashMap,
    future::poll_fn,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    sync::{LazyLock, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{io::ReadBuf, net::UdpSocket, time::timeout};
use windows_sys::Win32::NetworkManagement::{
    IpHelper::{GAA_FLAG_INCLUDE_GATEWAYS, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211},
    Ndis::IfOperStatusUp,
};

static SOCKETS: LazyLock<Mutex<HashMap<u64, UdpSocket>>> = LazyLock::new(Mutex::default);
pub(super) fn close(id: u64) {
    SOCKETS.lock().unwrap().remove(&id);
}

// Borrow only while polling. Promotion rebinds the discovery port immediately
// after close, even if a pending receive has not processed cancellation yet.
async fn poll_socket<T>(
    id: u64,
    mut poll: impl FnMut(&UdpSocket, &mut Context<'_>) -> Poll<io::Result<T>>,
) -> io::Result<T> {
    poll_fn(|cx| match SOCKETS.lock().unwrap().get(&id) {
        Some(socket) => poll(socket, cx),
        None => Poll::Ready(Err(io::ErrorKind::NotConnected.into())),
    })
    .await
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}

// The source of a received datagram is kept together with its bytes, so a
// discovery challenge is always scoped to the original IP address and port.
fn endpoint(input: &[u8]) -> io::Result<(SocketAddrV4, &[u8])> {
    let Some((&[a, b, c, d, hi, lo], rest)) = input.split_first_chunk::<6>() else {
        return Err(invalid());
    };
    Ok((
        SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), u16::from_be_bytes([hi, lo])),
        rest,
    ))
}

async fn exchange(input: &[u8]) -> io::Result<Vec<u8>> {
    let (local, data) = endpoint(input)?;
    let (gateway, request) = endpoint(data)?;
    if local.port() != 0 || gateway.port() == 0 || !matches!(request.len(), 2 | 12 | 60) {
        return Err(invalid());
    }
    let udp = UdpSocket::bind(local).await?;
    // Connected UDP filters replies from any other host or source port.
    udp.connect(gateway).await?;
    let mut buffer = vec![0; 65536];
    for delay in [250, 500] {
        udp.send(request).await?;
        if let Ok(result) = timeout(Duration::from_millis(delay), udp.recv(&mut buffer)).await {
            buffer.truncate(result?);
            return Ok(buffer);
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn addresses(local: Option<Ipv4Addr>) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    visit_adapters(GAA_FLAG_INCLUDE_GATEWAYS, |adapter| {
        if adapter.OperStatus != IfOperStatusUp {
            return Ok(false);
        }
        // Both lists borrow the adapter snapshot held by visit_adapters.
        let mut next = adapter.FirstUnicastAddress;
        while let Some(row) = unsafe { next.as_ref() } {
            if let Some(IpAddr::V4(addr)) = unsafe { ip(&row.Address) } {
                if local == Some(addr) {
                    let mut gateway = adapter.FirstGatewayAddress;
                    while let Some(g) = unsafe { gateway.as_ref() } {
                        if let Some(IpAddr::V4(v)) = unsafe { ip(&g.Address) }
                            && rd_network_ipv4(v.into()) == 1
                        {
                            result.extend_from_slice(&addr.octets());
                            result.extend_from_slice(&v.octets());
                            break;
                        }
                        gateway = g.Next;
                    }
                    return Ok(true);
                } else if local.is_none() && !addr.is_loopback() {
                    result.extend_from_slice(&addr.octets());
                }
            }
            next = row.Next;
        }
        Ok(false)
    })
    .map_err(|e| io::Error::from_raw_os_error(e as i32))?;
    Ok(result)
}

fn wake_adapters() -> io::Result<Vec<u8>> {
    let mut rows = Vec::new();
    // All pointers below borrow the snapshot for this callback only.
    visit_adapters(GAA_FLAG_INCLUDE_GATEWAYS, |adapter| unsafe {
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
    }).map_err(|e| io::Error::from_raw_os_error(e as i32))?;
    rows.sort_by_key(|row| (row.0, row.1));
    Ok(serde_json::to_vec(
        &rows
            .into_iter()
            .take(32)
            .map(|row| row.2)
            .collect::<Vec<_>>(),
    )?)
}

pub(super) async fn run(op: i32, id: u64, input: Vec<u8>, arg: i32) -> io::Result<Reply> {
    let data = match op {
        400 => {
            let (local, _) = endpoint(&input)?;
            let sock = UdpSocket::bind(local).await?;
            if arg == 1 {
                SockRef::from(&sock).set_multicast_if_v4(local.ip())?;
            }
            let port = sock.local_addr()?.port();
            let handle = next_id();
            SOCKETS.lock().unwrap().insert(handle, sock);
            return Ok(Reply {
                handle,
                data: port.to_be_bytes().into(),
            });
        }
        401 => {
            let mut buffer = vec![0u8; 65536 + 6];
            let mut payload = ReadBuf::new(&mut buffer[6..]);
            let peer = poll_socket(id, |sock, cx| sock.poll_recv_from(cx, &mut payload)).await?;
            let read = payload.filled().len();
            let IpAddr::V4(addr) = peer.ip() else {
                return Err(invalid());
            };
            buffer[..4].copy_from_slice(&addr.octets());
            buffer[4..6].copy_from_slice(&peer.port().to_be_bytes());
            buffer.truncate(read + 6);
            buffer
        }
        402 => {
            let (target, data) = endpoint(&input)?;
            if poll_socket(id, |sock, cx| sock.poll_send_to(cx, data, target.into())).await?
                != data.len()
            {
                return Err(io::ErrorKind::WriteZero.into());
            }
            Vec::new()
        }
        403 => exchange(&input).await?,
        404 => {
            // Select the outgoing Windows route without sending a probe.
            let (remote, _) = endpoint(&input)?;
            let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
            route.connect(remote).await?;
            let IpAddr::V4(local) = route.local_addr()?.ip() else {
                return Err(invalid());
            };
            if rd_network_ipv4(local.into()) != 1 {
                return Ok(Reply::default());
            }
            addresses(Some(local))?
        }
        405 => {
            let target: rd_controller::WakeSettings = serde_json::from_slice(&input)?;
            match target.send_local().await {
                Err(e) if e.kind() == io::ErrorKind::NetworkUnreachable => Vec::new(),
                value => serde_json::to_vec(&value?)?,
            }
        }
        406 => addresses(None)?,
        407 => wake_adapters()?,
        _ => return Err(invalid()),
    };
    Ok(data.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn discovery_preserves_the_datagram_and_sender() {
        let local = vec![127, 0, 0, 1, 0, 0];
        let a = run(400, 0, local.clone(), 0).await.unwrap();
        let b = run(400, 0, local, 0).await.unwrap();
        let mut packet = vec![127, 0, 0, 1];
        packet.extend(&b.data);
        packet.extend(b"fixture");
        run(402, a.handle, packet, 0).await.unwrap();
        let message = timeout(Duration::from_secs(2), run(401, b.handle, vec![], 0))
            .await
            .unwrap()
            .unwrap();
        let (sender, body) = endpoint(&message.data).unwrap();
        assert_eq!(sender.port().to_be_bytes().as_slice(), a.data);
        assert_eq!(body, b"fixture");
        let mut pending = std::pin::pin!(run(401, a.handle, vec![], 0));
        assert!(
            pending
                .as_mut()
                .poll(&mut Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        close(a.handle);
        let mut address = vec![127, 0, 0, 1];
        address.extend(&a.data);
        let rebound = run(400, 0, address, 0).await.unwrap();
        close(rebound.handle);
        close(b.handle);
        assert!(run(401, a.handle, vec![], 0).await.is_err());
    }
}
