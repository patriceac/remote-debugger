//! One Winsock handoff format for the verified standby and its receiver.
use std::{
    io,
    os::windows::io::{AsRawSocket, FromRawSocket},
};
use tokio::net::{TcpSocket, TcpStream};
use windows_sys::Win32::Networking::WinSock::{
    FROM_PROTOCOL_INFO, INVALID_SOCKET, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED,
    WSADuplicateSocketW, WSAGetLastError, WSANOTINITIALISED, WSAPROTOCOL_INFOW, WSASocketW,
};

pub fn duplicate(
    socket: &std::net::TcpStream,
    worker: u32,
) -> io::Result<[u8; size_of::<WSAPROTOCOL_INFOW>()]> {
    // Use a byte buffer with the exact native alignment and initialized padding.
    let mut info = WSAPROTOCOL_INFOW::default();
    if unsafe { WSADuplicateSocketW(socket.as_raw_socket() as usize, worker, &mut info) } != 0 {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    Ok(unsafe {
        std::mem::transmute::<WSAPROTOCOL_INFOW, [u8; size_of::<WSAPROTOCOL_INFOW>()]>(info)
    })
}

pub fn standby_socket(input: &[u8]) -> io::Result<TcpStream> {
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
    use std::{
        io::{Read, Write},
        net::{Ipv4Addr, TcpListener},
        process::{Command, Stdio},
        time::Duration,
    };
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

    #[test]
    fn queued_tls_header_survives_the_standby_exit() -> io::Result<()> {
        const WORKER: &str = "RD_TEST_STANDBY_HANDOFF";
        const PREFIX: [u8; 6] = [22, 3, 3, 0, 4, 1];
        let limit = Duration::from_secs(8);
        if std::env::var_os(WORKER).is_some() {
            let mut record = [0; size_of::<WSAPROTOCOL_INFOW>()];
            io::stdin().read_exact(&mut record)?;
            return tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let mut stream = standby_socket(&record)?;
                    timeout(limit, async {
                        let mut received = [0; 6];
                        stream.read_exact(&mut received).await?;
                        assert_eq!(received, PREFIX);
                        stream.write_all(&[42]).await
                    })
                    .await
                    .map_err(|_| io::ErrorKind::TimedOut)?
                });
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let mut client = std::net::TcpStream::connect(listener.local_addr()?)?;
        client.set_read_timeout(Some(limit))?;
        let (source, _) = listener.accept()?;
        client.write_all(&PREFIX)?;
        let mut worker = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "handoff::tests::queued_tls_header_survives_the_standby_exit",
            ])
            .env(WORKER, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let bytes = duplicate(&source, worker.id())?;
        drop(source);
        worker.stdin.take().unwrap().write_all(&bytes)?;
        let mut reply = [0];
        let result = client.read_exact(&mut reply);
        assert!(worker.wait()?.success());
        result?;
        assert_eq!(reply, [42]);
        Ok(())
    }
}
