//! Adopt a socket handed over by the verified standby broker.
use std::{io, os::windows::io::FromRawSocket};
use tokio::net::{TcpSocket, TcpStream};
use windows_sys::Win32::Networking::WinSock::{
    FROM_PROTOCOL_INFO, INVALID_SOCKET, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED,
    WSAGetLastError, WSANOTINITIALISED, WSAPROTOCOL_INFOW, WSASocketW,
};

pub(crate) fn standby_socket(input: &[u8]) -> io::Result<TcpStream> {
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
    TcpStream::from_std(socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::Ipv4Addr, os::windows::io::AsRawSocket, time::Duration};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        time::timeout,
    };
    #[test]
    fn truncated_delivery_never_reaches_winsock() {
        assert_eq!(
            standby_socket(&[]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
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
        let mut imported = standby_socket(payload).unwrap();
        drop(source);
        let mut data = [0];
        timeout(Duration::from_secs(3), imported.read_exact(&mut data))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(data, [22]);
    }
}
