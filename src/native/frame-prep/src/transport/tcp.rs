//! Direct connections, receiver/phone listeners and duplicated standby sockets.
//! The CLR holds opaque IDs, never Winsock handles or pointers into async state.
use super::{Reply, next_id};
use std::{
    collections::HashMap,
    future::poll_fn,
    io,
    net::{Ipv4Addr, SocketAddr},
    os::windows::io::{AsRawSocket, FromRawSocket},
    sync::{Arc, LazyLock, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpSocket, TcpStream, lookup_host,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::Mutex as AsyncMutex,
};
use windows_sys::Win32::Networking::WinSock::{
    FROM_PROTOCOL_INFO, INVALID_SOCKET, SO_EXCLUSIVEADDRUSE, SOL_SOCKET,
    WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSAGetLastError, WSANOTINITIALISED,
    WSAPROTOCOL_INFOW, WSASocketW, setsockopt,
};

const CONNECT: i32 = 100;
const LISTEN: i32 = 101;
const EXCLUSIVE: i32 = 102;
const ACCEPT: i32 = 103;
const RECEIVE: i32 = 104;
const PEEK: i32 = 105;
const SEND: i32 = 106;
const IMPORT: i32 = 107;

struct Duplex {
    read: AsyncMutex<OwnedReadHalf>,
    write: AsyncMutex<OwnedWriteHalf>,
}

enum Socket {
    Listener(TcpListener),
    Stream(Arc<Duplex>),
}

static SOCKETS: LazyLock<Mutex<HashMap<u64, Socket>>> = LazyLock::new(Mutex::default);

fn register(socket: Socket, address: SocketAddr) -> io::Result<Reply> {
    let SocketAddr::V4(address) = address else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let mut data = address.ip().octets().to_vec();
    data.extend_from_slice(&address.port().to_be_bytes());
    let handle = next_id();
    SOCKETS.lock().unwrap().insert(handle, socket);
    Ok(Reply { handle, data })
}

fn stream(socket: TcpStream) -> io::Result<Reply> {
    socket.set_nodelay(true)?;
    let address = socket.peer_addr()?;
    let (read, write) = socket.into_split();
    register(
        Socket::Stream(Arc::new(Duplex {
            read: AsyncMutex::new(read),
            write: AsyncMutex::new(write),
        })),
        address,
    )
}

fn listen(input: &[u8], backlog: i32, exclusive: bool) -> io::Result<Reply> {
    let [a, b, c, d, hi, lo] = *input else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let socket = TcpSocket::new_v4()?;
    if exclusive {
        let enabled = 1i32;
        // The phone callback must not share its port with another listener.
        if unsafe {
            setsockopt(
                socket.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                (&raw const enabled).cast(),
                size_of::<i32>() as i32,
            )
        } != 0
        {
            return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
        }
    }
    socket.bind(SocketAddr::from((
        Ipv4Addr::new(a, b, c, d),
        u16::from_be_bytes([hi, lo]),
    )))?;
    let listener = socket.listen(
        backlog
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidInput)?,
    )?;
    let address = listener.local_addr()?;
    register(Socket::Listener(listener), address)
}

fn import(input: &[u8]) -> io::Result<Reply> {
    if input.len() != size_of::<WSAPROTOCOL_INFOW>() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // WSADuplicateSocketW supplies one complete record for this exact worker.
    // Copy to aligned storage before handing it to Winsock. Only the returned
    // socket belongs to the worker, even if configuring the stream later fails.
    let info = unsafe { input.as_ptr().cast::<WSAPROTOCOL_INFOW>().read_unaligned() };
    let open = || unsafe {
        WSASocketW(
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            &info,
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    };
    let mut raw = open();
    if raw == INVALID_SOCKET && unsafe { WSAGetLastError() } == WSANOTINITIALISED {
        // A standby delivery may be the first networking call in this process.
        drop(TcpSocket::new_v4()?);
        raw = open();
    }
    if raw == INVALID_SOCKET {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    let socket = unsafe { std::net::TcpStream::from_raw_socket(raw as _) };
    socket.set_nonblocking(true)?;
    stream(TcpStream::from_std(socket)?)
}

pub(super) fn close(handle: u64) {
    // The runtime has already cancelled pending calls. Unbind synchronously
    // so promotion can immediately reuse the loopback port.
    SOCKETS.lock().unwrap().remove(&handle);
}

pub(super) async fn run(op: i32, handle: u64, input: Vec<u8>, arg: i32) -> io::Result<Reply> {
    match op {
        CONNECT => {
            let name = std::str::from_utf8(&input).map_err(|_| io::ErrorKind::InvalidInput)?;
            let port = u16::try_from(arg).map_err(|_| io::ErrorKind::InvalidInput)?;
            // The receiver binds IPv4 only. Never spend the direct-route
            // deadline attempting IPv6 first for a dual-stack DNS name.
            let addresses: Vec<_> = lookup_host((name, port))
                .await?
                .filter(SocketAddr::is_ipv4)
                .collect();
            return stream(TcpStream::connect(&addresses[..]).await?);
        }
        LISTEN | EXCLUSIVE => return listen(&input, arg, op == EXCLUSIVE),
        IMPORT => return import(&input),
        ACCEPT => {
            // Only the poll borrows the listener. Stop cannot be delayed
            // by an outstanding accept or by the CLR task scheduler.
            let (tcp, _) = poll_fn(|cx| {
                let guard = SOCKETS.lock().unwrap();
                match guard.get(&handle) {
                    Some(Socket::Listener(active)) => active.poll_accept(cx),
                    _ => std::task::Poll::Ready(Err(io::ErrorKind::NotConnected.into())),
                }
            })
            .await?;
            return stream(tcp);
        }
        _ => {}
    }
    let tcp = match SOCKETS.lock().unwrap().get(&handle) {
        Some(Socket::Stream(tcp)) => Arc::clone(tcp),
        _ => return Err(io::ErrorKind::NotConnected.into()),
    };
    match op {
        RECEIVE | PEEK if (1..=65536).contains(&arg) => {
            let mut data = vec![0; arg as usize];
            let mut reader = tcp.read.lock().await;
            let count = if op == PEEK {
                reader.peek(&mut data).await?
            } else {
                reader.read(&mut data).await?
            };
            data.truncate(count);
            Ok(data.into())
        }
        SEND => {
            tcp.write.lock().await.write_all(&input).await?;
            Ok(Reply::default())
        }
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn callback_peek_preserves_tls_and_stop_releases_pending_listener() {
        timeout(Duration::from_secs(5), async {
            let listener = listen(&[127, 0, 0, 1, 0, 0], 8, true).unwrap();
            let port = u16::from_be_bytes([listener.data[4], listener.data[5]]);
            let peer = run(CONNECT, 0, b"localhost".to_vec(), port.into())
                .await
                .unwrap()
                .handle;
            let accepted = run(ACCEPT, listener.handle, vec![], 0)
                .await
                .unwrap()
                .handle;
            run(SEND, peer, vec![22], 0).await.unwrap();
            for op in [PEEK, RECEIVE] {
                assert_eq!(run(op, accepted, vec![], 1).await.unwrap().data, [22]);
            }
            close(peer);
            assert!(
                run(RECEIVE, accepted, vec![], 1)
                    .await
                    .unwrap()
                    .data
                    .is_empty()
            );
            close(accepted);
            let mut waiting = std::pin::pin!(run(ACCEPT, listener.handle, vec![], 0));
            tokio::select! {
                biased;
                _ = &mut waiting => panic!("accept completed without a client"),
                _ = tokio::task::yield_now() => {}
            }
            close(listener.handle);
            assert!(waiting.await.is_err());
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn standby_import_keeps_the_queued_client_hello_after_handoff() {
        use windows_sys::Win32::Networking::WinSock::WSADuplicateSocketW;
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (source, _) = listener.accept().unwrap();
        client.write_all(&[22]).await.unwrap();
        let mut info = WSAPROTOCOL_INFOW::default();
        assert_eq!(
            unsafe {
                WSADuplicateSocketW(
                    source.as_raw_socket() as usize,
                    std::process::id(),
                    &mut info,
                )
            },
            0
        );
        let payload = unsafe {
            std::slice::from_raw_parts((&raw const info).cast(), size_of::<WSAPROTOCOL_INFOW>())
        };
        let imported = import(payload).unwrap().handle;
        drop(source);
        let data = timeout(Duration::from_secs(3), run(RECEIVE, imported, vec![], 1))
            .await
            .unwrap()
            .unwrap()
            .data;
        close(imported);
        assert_eq!(data, [22]);
    }
}
