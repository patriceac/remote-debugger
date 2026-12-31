//! Shared transport runtime. Host buffers are borrowed only during submission
//! and completion. No CLR pointer is dereferenced while waiting for the OS.
mod http;
mod tcp;
mod udp;
mod websocket;

use std::{
    collections::HashMap,
    io,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::oneshot,
};

static RUNTIME: LazyLock<io::Result<Runtime>> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("rd-transport")
        .enable_io()
        .enable_time()
        .build()
});

fn next_id() -> u64 {
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Default)]
struct Reply {
    handle: u64,
    data: Vec<u8>,
}
impl From<Vec<u8>> for Reply {
    fn from(data: Vec<u8>) -> Self {
        Self { handle: 0, data }
    }
}

struct Pending {
    handle: u64,
    cancel: oneshot::Sender<()>,
}
static PENDING: LazyLock<Mutex<HashMap<u64, Pending>>> = LazyLock::new(Mutex::default);
type Complete = extern "system" fn(usize, i32, u64, *const u8, usize) -> i32;

async fn run(op: i32, handle: u64, input: Vec<u8>, arg: i32) -> io::Result<Reply> {
    match op {
        100..=199 => tcp::run(op, handle, input, arg).await,
        200..=299 => websocket::run(op, handle, input, arg).await,
        300..=399 => http::run(op, handle, input, arg).await,
        400..=499 => udp::run(op, handle, input, arg).await,
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

fn status(e: &io::Error) -> i32 {
    // Only numeric error codes cross this boundary. In particular a failed
    // request must never copy signed headers, tickets or a URL to diagnostics.
    e.raw_os_error()
        .filter(|n| *n > 0)
        .unwrap_or(match e.kind() {
            io::ErrorKind::TimedOut => 10060,
            io::ErrorKind::ConnectionReset => 10054,
            io::ErrorKind::AddrInUse => 10048,
            io::ErrorKind::AddrNotAvailable => 10049,
            io::ErrorKind::ConnectionRefused => 10061,
            io::ErrorKind::NotConnected => 10057,
            io::ErrorKind::PermissionDenied => 10013,
            io::ErrorKind::InvalidInput => 10022,
            _ => -2,
        })
}

/// # Safety
/// The input is readable until this function returns. A nonzero return
/// transfers the context to exactly one callback, possibly before return.
/// The callback copies the result synchronously and never unwinds into Rust.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_io_start(
    op: i32,
    handle: u64,
    input: *const u8,
    len: usize,
    arg: i32,
    context: usize,
    complete: Complete,
) -> u64 {
    let (Ok(runtime), Some(data)) = (&*RUNTIME, unsafe { crate::identity::bytes(input, len) })
    else {
        return 0;
    };
    let data = data.to_vec();
    let (cancel, stopped) = oneshot::channel();
    let id = next_id();
    PENDING
        .lock()
        .unwrap()
        .insert(id, Pending { handle, cancel });
    runtime.spawn(async move {
        // Poll cancellation before the socket. On a completed open/accept the
        // new handle belongs to the callback, even if a late cancel races it.
        let result = tokio::select! {
            biased;
            _ = stopped => None,
            result = run(op,handle,data,arg) => Some(result),
        };
        // Close can unbind between polling the cancellation signal and
        // polling the socket. Report cancellation in either ordering.
        let cancelled = PENDING.lock().unwrap().remove(&id).is_none();
        let (code, reply) = match result {
            Some(Ok(reply)) => (0, reply),
            Some(Err(_)) if cancelled => (-1, Reply::default()),
            Some(Err(error)) => (status(&error), Reply::default()),
            None => (-1, Reply::default()),
        };
        if complete(
            context,
            code,
            reply.handle,
            reply.data.as_ptr(),
            reply.data.len(),
        ) != 1
            && reply.handle != 0
        {
            rd_io_close(op, reply.handle);
        }
    });
    id
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_io_cancel(id: u64) {
    if let Some(pending) = PENDING.lock().unwrap().remove(&id) {
        let _ = pending.cancel.send(());
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_io_close(op: i32, handle: u64) {
    if handle == 0 {
        return;
    }
    // Dropping a sender wakes its select, including an outstanding accept
    // or receive whose task still owns a strong reference to the socket.
    PENDING.lock().unwrap().retain(|_, p| p.handle != handle);
    match op {
        100..=199 => tcp::close(handle),
        200..=299 => websocket::close(handle),
        400..=499 => udp::close(handle),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    extern "system" fn completed(context: usize, code: i32, _: u64, _: *const u8, _: usize) -> i32 {
        // Each successful submission owns exactly one boxed sender.
        let sender = unsafe { Box::from_raw(context as *mut mpsc::Sender<i32>) };
        let _ = sender.send(code);
        1
    }

    #[test]
    fn closing_discovery_cancels_the_outstanding_receive() {
        let runtime = RUNTIME.as_ref().unwrap();
        for _ in 0..16 {
            let socket = runtime
                .block_on(run(400, 0, vec![127, 0, 0, 1, 0, 0], 0))
                .unwrap();
            let (send, receive) = mpsc::channel::<i32>();
            let context = Box::into_raw(Box::new(send)) as usize;
            let request = unsafe {
                rd_io_start(
                    401,
                    socket.handle,
                    std::ptr::null(),
                    0,
                    0,
                    context,
                    completed,
                )
            };
            assert_ne!(request, 0);
            rd_io_close(400, socket.handle);
            assert_eq!(receive.recv_timeout(Duration::from_secs(3)).unwrap(), -1);
        }
    }
}
