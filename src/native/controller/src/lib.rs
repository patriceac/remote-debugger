//! Windows controller for explicitly selected, approved RD support sessions.
// Diagnostics only include counters, stages, ordinals and classified outcomes.
// Never pass endpoint names, fingerprints, response bodies, or full errors.
macro_rules! discovery_log {
    ($fmt:literal $(, $value:expr)* $(,)?) => {
        if std::env::var("RD_DISCOVERY_DIAGNOSTICS").as_deref()==Ok("1") {
            eprintln!(concat!("RD discovery ",$fmt) $(, $value)*);
        }
    };
}
mod discovery;
mod enrollment;
mod pairing;
mod phone;
mod preferences;
mod relay;
mod session;
mod stream;
mod transport;
mod wire;

pub use discovery::{Peer, RosterChange};
pub use enrollment::{device_fingerprint, is_admin};
pub use phone::{PhoneMatch, PhonePairing, PhoneQr};
pub use preferences::{DeviceOptions, WakeSettings};
use relay::Network;
pub use session::Session;
pub use session::clipboard::Clipboard;
pub use session::files::{TransferProgress, VerifiedTransfer};
pub use session::input::{InputEvent, InputTarget, MouseButton, PhoneAction};
use std::{io, path::Path, sync::Arc};
pub use stream::{Frame, Geometry, StreamOptions, recoverable_stream_error};
use tokio::runtime::{Builder, Runtime};
pub use wire::remote_error_code;

/// Blocking entry points for a desktop worker. Constructing a controller reads
/// the current Windows user's enrollment only. Network use is explicit.
#[derive(Clone)]
pub struct Controller {
    network: Arc<Network>,
    runtime: Arc<Runtime>,
}

impl Controller {
    pub fn open(root: impl AsRef<Path>) -> io::Result<Self> {
        let network = Network::new(enrollment::Enrollment::open(root.as_ref())?)?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .enable_time()
            .thread_name("RD controller")
            .build()?;
        Ok(Self {
            network: Arc::new(network),
            runtime: Arc::new(runtime),
        })
    }

    pub fn cached(&self) -> io::Result<Vec<Peer>> {
        discovery::cached(&self.network)
    }

    /// Fetch enrolled-device reports without requesting a check or installation.
    pub fn update_reports(&self) -> io::Result<serde_json::Value> {
        self.runtime.block_on(discovery::reports(&self.network))
    }

    /// A visible controller refresh records last-seen history for approved
    /// members. Read-only and view-only callers never edit the device cache.
    pub fn refresh_desktop(&self) -> io::Result<Vec<Peer>> {
        self.runtime
            .block_on(discovery::discover(
                &self.network,
                env!("CARGO_PKG_VERSION"),
                true,
            ))
            .map(|(peers, _)| peers)
    }

    pub fn discover_read_only(&self) -> io::Result<Vec<Peer>> {
        self.discover_with_fallback().map(|(peers, _)| peers)
    }

    pub fn discover_with_fallback(&self) -> io::Result<(Vec<Peer>, bool)> {
        self.runtime.block_on(discovery::discover(
            &self.network,
            env!("CARGO_PKG_VERSION"),
            false,
        ))
    }

    /// Equivalent to the installed desktop's local_devices request. Waits for
    /// authenticated discovery only, with no follow-up device status connections.
    pub fn discover_presence_with_fallback(&self) -> io::Result<(Vec<Peer>, bool)> {
        self.runtime.block_on(discovery::presence(&self.network))
    }

    pub fn selected(&self) -> Option<String> {
        let raw =
            enrollment::read(&self.network.profile.root.join("selected-device.dpapi")).ok()?;
        (raw.len() == 32).then(|| hex::encode_upper(&raw))
    }

    pub fn remember(&self, peer: &Peer) -> io::Result<()> {
        self.network.check()?;
        if !is_hex(&peer.fingerprint, 64) {
            return Err(invalid("Invalid selected device."));
        }
        if self.selected().as_deref() == Some(&peer.fingerprint) {
            return Ok(());
        }
        let mut bytes =
            hex::decode(&peer.fingerprint).map_err(|_| invalid("Invalid device ID."))?;
        enrollment::save(
            &self.network.profile.root,
            "selected-device.dpapi",
            &mut bytes,
        )
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Device or controller access denied.",
    )
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    use sha2::{Digest, Sha256};
    format!("{:X}", Sha256::digest(bytes))
}
