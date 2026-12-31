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
pub mod catalog;
mod discovery;
mod enrollment;
pub mod jobs;
pub mod pairing;
pub mod phone;
mod preferences;
mod relay;
mod saved;
mod session;
mod stream;
mod transport;
pub mod wire;

pub use discovery::{Peer, RosterChange, display_id, probe_lan, roster};
pub use enrollment::binary as executable_hash;
pub use enrollment::{
    AUTHORITY, admin_message, checked_authority, device_fingerprint, is_admin, protect_data,
    read as read_protected,
};
pub use phone::{PhoneMatch, PhonePairing, PhoneQr};
pub use preferences::{DeviceOptions, WakeSettings, automatic_wan_enabled};
use relay::Network;
pub use relay::{relay_stream, relay_websocket_config};
pub use saved::{SavedClient, SavedFrames, inspect_heartbeat};
pub use session::clipboard::Clipboard;
pub use session::files::{
    DesktopDrop, TransferProgress, VerifiedTransfer, bulk as file_transfer,
    path_check as file_path_check, transfer_descriptor, valid_transfer_name,
    validate_entries as validate_transfer_entries,
};
pub use session::grant::CliGrant;
pub use session::input::{
    AssistedAction, InputEvent, InputTarget, MouseButton, PhoneAction, input_declined,
};
pub use session::power::{PowerOperation, PowerOutcome, PowerStage};
pub use session::{Session, ToolAvailability, TransportInfo};
use std::{collections::HashMap, io, path::Path, sync::Arc};
pub use stream::{Frame, Geometry, StreamOptions, WindowsProgress, recoverable_stream_error};
use tokio::runtime::{Builder, Runtime};
pub use transport::{controller_certificate, provider as tls_provider, receive_local_probe};
pub use wire::remote_error_code;

/// Blocking entry points for a desktop worker. Constructing a controller reads
/// the current Windows user's enrollment only. Network use is explicit.
#[derive(Clone)]
pub struct Controller {
    network: Arc<Network>,
    runtime: Arc<Runtime>,
    failures: Option<std::sync::mpsc::SyncSender<(&'static str, io::ErrorKind)>>,
}

impl Controller {
    /// The installed Take Control shortcut uses this same role check as the GUI.
    pub fn trial_profile(root: &Path) -> bool {
        enrollment::Enrollment::desktop(root).is_ok_and(|p| {
            p.lan_only() || p.relay_url.trim_end_matches('/') == relay::WINDOWS_ORIGIN
        })
    }

    pub fn open_desktop(root: &Path) -> io::Result<Self> {
        Self::new(enrollment::Enrollment::desktop(root)?)
    }

    pub fn lan_only(&self) -> bool {
        self.network.profile.lan_only()
    }

    pub fn open(root: impl AsRef<Path>) -> io::Result<Self> {
        Self::new(enrollment::Enrollment::open(root.as_ref())?)
    }

    fn new(profile: enrollment::Enrollment) -> io::Result<Self> {
        let network = Network::new(profile)?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .enable_time()
            .thread_name("RD controller")
            .build()?;
        Ok(Self {
            network: Arc::new(network),
            runtime: Arc::new(runtime),
            failures: None,
        })
    }

    /// Revalidate the current Windows user's original controller profile locally.
    /// This does not discover devices, refresh access or open a session.
    pub fn check_role(&self) -> io::Result<()> {
        self.network.check()
    }

    pub fn cached(&self) -> io::Result<Vec<Peer>> {
        discovery::cached(&self.network)
    }

    /// Fetch enrolled-device reports without requesting a check or installation.
    pub fn update_reports(&self) -> io::Result<serde_json::Value> {
        self.runtime.block_on(discovery::reports(&self.network))
    }

    /// Read only the current user's historical estimates for active, approved
    /// Windows peers. Unknown hosts and the legacy combined samples stay local.
    pub fn update_timings(
        &self,
        active: &[&str],
    ) -> io::Result<HashMap<String, HashMap<String, f64>>> {
        if active.is_empty() {
            return Ok(HashMap::new());
        }
        self.network.check()?;
        let raw = enrollment::read(&self.network.profile.root.join("update-timings.dpapi"))?;
        let approved = self.network.approved.read().map_err(|_| denied())?;
        active_timings(&raw, active, &approved)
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

fn active_timings(
    raw: &[u8],
    active: &[&str],
    approved: &HashMap<String, String>,
) -> io::Result<HashMap<String, HashMap<String, f64>>> {
    let mut history: HashMap<String, HashMap<String, f64>> = serde_json::from_slice(raw)?;
    history.retain(|id, samples| {
        samples.retain(|stage, value| {
            matches!(stage.as_str(), "restart" | "reconnect") && (0.25..3600.).contains(value)
        });
        !samples.is_empty()
            && active.contains(&id.as_str())
            && approved
                .get(id)
                .is_some_and(|platform| platform == "windows")
    });
    Ok(history)
}

#[test]
fn timing_history_is_limited_to_active_approved_windows_peers() {
    let approved = HashMap::from([
        ("pc".to_owned(), "windows".to_owned()),
        ("phone".to_owned(), "android".to_owned()),
        ("idle".to_owned(), "windows".to_owned()),
    ]);
    let blob = br#"{"pc":{"restart":3,"reconnect":3600,"restarting":4},
        "other":{"restart":8},"phone":{"restart":5},"idle":{"restart":4}}"#;
    let history = active_timings(blob, &["pc", "other", "phone"], &approved).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history["pc"], HashMap::from([("restart".into(), 3.)]));
    assert!(active_timings(b"broken", &["pc"], &approved).is_err());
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
