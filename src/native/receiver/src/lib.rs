//! Windows idle presence. Session authorization stays with the signed RD client.

mod direct;
mod discovery;
mod private;
mod profile;
mod relay;

pub use discovery::discover_local;
pub use private::Profile;
pub use relay::Channel;

use profile::Enrollment;
use std::{
    io,
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{net::UdpSocket, runtime::Builder, sync::oneshot, time::sleep};

const PORT: u16 = 45832;

#[derive(Debug)]
pub enum StartError {
    Missing,
    Disabled,
    Revoked,
    Unsupported,
    Invalid,
    Io(io::Error),
}

impl From<io::Error> for StartError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug)]
pub enum Event {
    Ready,
    RelayConnected {
        connected: bool,
        public_ip: String,
    },
    Removed,
    ProfileChanged,
    Incoming(TcpStream),
    Open {
        channel: String,
        controller_ip: String,
    },
    Stopped,
}

pub struct Presence {
    fingerprint: String,
    support_id: String,
    sharing_scope: String,
    shutdown: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
}

impl Presence {
    /// 'root' is the broker's existing protected Unattended directory.
    /// The caller drains the bounded queue and owns each transferred TCP stream.
    pub fn start(
        root: &Path,
        registered_sid: &str,
        events: SyncSender<Event>,
    ) -> Result<Self, StartError> {
        let enrollment = Enrollment::load(root, registered_sid)?;
        let fingerprint = enrollment.identity.fingerprint().to_owned();
        let support_id = enrollment.support_id();
        let sharing_scope = enrollment.sharing_scope.clone();
        let network = relay::Network::new()?;
        let runtime = Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        // The session worker will bind the accepted socket to its own IOCP.
        // Registering it with Tokio here would prevent that handoff.
        let tcp = TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT))?;
        tcp.set_nonblocking(true)?;
        let udp = runtime.block_on(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT + 1)))?;
        let (close, cancelled) = mpsc::channel();
        let (ended, complete) = oneshot::channel();
        // Publish readiness before any accepted socket can fill the broker queue.
        let _ = events.try_send(Event::Ready);
        let incoming = events.clone();
        let direct = thread::Builder::new()
            .name("rd-accept".into())
            .spawn(move || {
                let _ = direct::listen(tcp, &incoming, cancelled);
                let _ = ended.send(());
            })?;
        let (shutdown, quit) = oneshot::channel();
        let running = Arc::new(AtomicBool::new(true));
        let active = running.clone();
        let worker = thread::Builder::new()
            .name("rd-presence".into())
            .spawn(move || {
                let reason = runtime.block_on(async {
                    tokio::select! {
                        biased;
                        _ = quit => None,
                        e = watch(&enrollment) => Some(e),
                        _ = network.until_revoked(&enrollment, &events) => {
                            active.store(false, Ordering::Release);
                            Some(enrollment.revoked_by_relay())
                        }
                        _ = complete => None,
                        _ = discovery::serve(udp, &network, &enrollment) => None,
                    }
                });
                active.store(false, Ordering::Release);
                drop(close);
                let _ = direct.join();
                // A pending system DNS lookup must not keep SCM stop blocked.
                runtime.shutdown_background();
                if let Some(reason) = reason {
                    let _ = events.try_send(reason);
                }
                let _ = events.try_send(Event::Stopped);
            })?;
        Ok(Self {
            fingerprint,
            support_id,
            sharing_scope,
            shutdown: Some(shutdown),
            worker: Some(worker),
            running,
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn support_id(&self) -> &str {
        &self.support_id
    }
    pub fn sharing_scope(&self) -> &str {
        &self.sharing_scope
    }
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
            && self.worker.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn stop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        self.stop()
    }
}

async fn watch(profile: &Enrollment) -> Event {
    loop {
        if let Some(event) = profile.changed() {
            return event;
        }
        sleep(Duration::from_millis(500)).await;
    }
}
