use super::Event;
use std::{
    io,
    net::{TcpListener, TcpStream},
    os::windows::io::AsRawSocket,
    sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    time::{Duration, Instant},
};
use windows_sys::Win32::Networking::WinSock::{
    POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, WSAPOLLFD, WSAPoll,
};

const SLOTS: usize = 12;
const WAIT: Duration = Duration::from_secs(3);

// Only a TLS ClientHello can wake the full receiver. Keep every byte on the
// socket for Schannel, which performs the actual handshake and authentication.
// PhoneWan reverse tickets belong to the controller, never machine presence.
fn client_hello(socket: &TcpStream) -> io::Result<bool> {
    let mut prefix = [0; 6];
    match socket.peek(&mut prefix) {
        Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
        Ok(n)
            if prefix[0] != 22
                || n > 1 && prefix[1] != 3
                || n > 2 && !(1..=3).contains(&prefix[2]) =>
        {
            Err(io::ErrorKind::InvalidData.into())
        }
        Ok(6) => {
            let length = u16::from_be_bytes([prefix[3], prefix[4]]);
            if !(1..=16384).contains(&length) || prefix[5] != 1 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(true)
        }
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) fn listen(
    listener: TcpListener,
    events: &SyncSender<Event>,
    quit: Receiver<()>,
) -> io::Result<()> {
    let mut pending = Vec::with_capacity(SLOTS);
    let mut poll = WSAPOLLFD {
        fd: listener.as_raw_socket() as usize,
        events: POLLRDNORM,
        revents: 0,
    };
    while matches!(quit.try_recv(), Err(TryRecvError::Empty)) {
        // Peeking a fragmented TLS header keeps the socket readable. Poll just
        // the listener and revisit partial handshakes at a bounded interval.
        if pending.len() == SLOTS {
            if !matches!(
                quit.recv_timeout(Duration::from_millis(12)),
                Err(RecvTimeoutError::Timeout)
            ) {
                break;
            }
        } else {
            let wait = if pending.is_empty() { 125 } else { 12 };
            // WSAPoll borrows the one descriptor, backed by the live listener.
            let count = unsafe { WSAPoll(&mut poll, 1, wait) };
            if count < 0 || poll.revents & (POLLERR | POLLHUP | POLLNVAL) != 0 {
                return Err(io::Error::last_os_error());
            }
            if count > 0 {
                match listener.accept() {
                    Ok((socket, _)) => {
                        if socket.set_nonblocking(true).is_ok() {
                            pending.push((socket, Instant::now() + WAIT));
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::ConnectionAborted
                        ) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        for i in (0..pending.len()).rev() {
            let (socket, expires) = &pending[i];
            if *expires <= Instant::now() {
                pending.swap_remove(i);
                continue;
            }
            match client_hello(socket) {
                Ok(false) => continue,
                Err(_) => {
                    pending.swap_remove(i);
                }
                Ok(true) => {
                    let (socket, _) = pending.swap_remove(i);
                    if socket.set_nodelay(true).is_err() || socket.set_nonblocking(false).is_err() {
                        continue;
                    }
                    if let Err(TrySendError::Disconnected(_)) =
                        events.try_send(Event::Incoming(socket))
                    {
                        return Ok(());
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn hands_off_only_tls_without_consuming_the_header() {
    use std::{
        io::{Read, Write},
        sync::mpsc,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let (events, rx) = mpsc::sync_channel(SLOTS);
    let (stop, quit) = mpsc::channel();
    let worker = std::thread::spawn(move || listen(listener, &events, quit));
    let _probe = TcpStream::connect(address).unwrap();
    let mut http = TcpStream::connect(address).unwrap();
    http.write_all(b"GET / HTTP/1.1\r\n").unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    let bytes = [22, 3, 1, 0, 8, 1, 0, 0, 4];
    client.write_all(&bytes[..2]).unwrap();
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(75)),
        Err(RecvTimeoutError::Timeout)
    ));
    client.write_all(&bytes[2..]).unwrap();
    let Event::Incoming(mut socket) = rx.recv_timeout(Duration::from_secs(2)).unwrap() else {
        panic!("expected socket")
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut preserved = [0; 9];
    socket.read_exact(&mut preserved).unwrap();
    assert_eq!(preserved, bytes);
    drop(stop);
    worker.join().unwrap().unwrap();
    drop((socket, client, http, _probe));
    assert!(TcpListener::bind(address).is_ok());
}
