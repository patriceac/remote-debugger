//! Same-user CLI access to a grant owned by the active viewer. Attached
//! commands cannot pair, publish, keep a session alive or end a viewer.
use super::{AtomicBool, Controller, Duration, Instant, Peer, Route, Session, State};
use crate::{denied, digest, discovery::session_id, enrollment, invalid, is_hex};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FileDispositionInfo, SetFileInformationByHandle,
};
use zeroize::Zeroizing;

const CONNECTION: &str = "controller.connection";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Saved<'a> {
    pub host: &'a str,
    pub port: u16,
    pub fingerprint: &'a str,
    pub token: &'a str,
    #[serde(default)]
    pub relay_url: &'a str,
    #[serde(default)]
    pub direct_host: &'a str,
    #[serde(default)]
    pub direct_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wan_endpoint: Option<crate::discovery::Endpoint>,
    #[serde(default)]
    pub platform: &'a str,
    #[serde(default, skip_serializing_if = "str::is_empty")]
    pub native_lease: &'a str,
    #[serde(default, skip_serializing_if = "str::is_empty")]
    pub native_owner: &'a str,
}

fn lease_path(root: &Path, lease: &str) -> io::Result<PathBuf> {
    if !is_hex(lease, 32) {
        return Err(denied());
    }
    Ok(root.join(format!("controller-{lease}.active")))
}

pub(crate) fn identifier(fingerprint: &str, token: &str) -> String {
    format!(
        "{:X}",
        Sha256::new()
            .chain_update(fingerprint)
            .chain_update("|")
            .chain_update(token)
            .finalize()
    )
}

pub(crate) fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "The selected device or support session changed. Call remote_status again.",
    )
}

pub(crate) fn target(id: &str, phone: bool, report: &Value) -> io::Result<String> {
    let detail = if phone {
        let name = report["machine"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .ok_or_else(denied)?;
        format!("android|{name}")
    } else {
        let pid = report["processId"]
            .as_u64()
            .filter(|p| *p > 0 && *p <= i32::MAX as u64)
            .ok_or_else(denied)?;
        let started = report["session"]["startedUtc"]
            .as_str()
            .ok_or_else(denied)?;
        OffsetDateTime::parse(started, &Rfc3339)
            .map_err(|_| invalid("Missing support session start."))?;
        let generation = super::desktop_generation(report)?;
        if generation > 0 {
            format!("{pid}|{started}|{generation}")
        } else {
            format!("{pid}|{started}")
        }
    };
    Ok(format!("{id}.{}", digest(detail)))
}

impl<'a> Saved<'a> {
    pub(crate) fn parse(data: &'a [u8]) -> io::Result<Self> {
        let grant: Self =
            serde_json::from_slice(data).map_err(|_| invalid("Invalid local session grant."))?;
        if !is_hex(grant.fingerprint, 64)
            || !is_hex(grant.token, 64)
            || !matches!(grant.platform, "" | "windows" | "android")
            || !(grant.native_lease.is_empty() || is_hex(grant.native_lease, 32))
            || !grant.native_owner.is_empty()
                && (grant.native_lease.is_empty() || !is_hex(grant.native_owner, 64))
        {
            return Err(denied());
        }
        Ok(grant)
    }

    fn live_viewer(&self, root: &Path) -> io::Result<()> {
        if self.native_owner.is_empty() || !lease_path(root, self.native_lease)?.try_exists()? {
            return Err(changed());
        }
        Ok(())
    }

    fn require_image(&self, root: &Path) -> io::Result<()> {
        self.live_viewer(root)?;
        if self.native_owner != enrollment::binary()? {
            return Err(denied());
        }
        Ok(())
    }

    pub(crate) fn peer(&self, origin: &hyper::Uri) -> io::Result<Peer> {
        let (host, port, support_id) = if self.relay_url.is_empty() {
            (self.host, self.port, String::new())
        } else {
            if self.relay_url.parse::<hyper::Uri>().ok().as_ref() != Some(origin)
                || self.port != 443
            {
                return Err(denied());
            }
            session_id(self.host)?;
            (self.direct_host, self.direct_port, self.host.to_owned())
        };
        if support_id.is_empty()
            && (port == 0
                || crate::preferences::host(host).is_err()
                || !self.native_lease.is_empty() && host.parse::<std::net::Ipv4Addr>().is_err())
        {
            return Err(denied());
        }
        Ok(Peer {
            host: host.into(),
            port,
            support_id,
            online: true,
            fingerprint: self.fingerprint.to_owned(),
            platform: if self.platform == "android" {
                "android"
            } else {
                "windows"
            }
            .into(),
            ..Default::default()
        })
    }

    pub(crate) fn matches(&self, id: &str) -> bool {
        identifier(self.fingerprint, self.token) == id
    }
}

// Read, compare and mark the *same handle* for deletion. A switch of viewers
// can never cause a prior owner to remove another session's file by name.
fn forget_matching(root: &Path, lease: &str, id: &str) -> io::Result<()> {
    forget_if(&root.join(CONNECTION), |saved| {
        saved.native_lease == lease && saved.matches(id)
    })
}

impl crate::SavedClient {
    /// Retire only this standalone grant. Never unlink a live viewer's lease.
    pub fn forget_if_current(&self, root: &Path) -> io::Result<()> {
        forget_matching(root, "", &self.connection_id())
    }
}

pub(crate) fn remove_unleased(path: &Path) -> io::Result<()> {
    forget_if(path, |saved| saved.native_lease.is_empty())
}

pub(crate) fn retire_legacy_relay(root: &Path) -> io::Result<()> {
    // Historical records may include keys the strict current parser rejects.
    // Inspect only the two fields needed to identify an obsolete relay grant.
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Legacy<'a> {
        relay_url: &'a str,
        native_lease: &'a str,
    }
    match forget_bytes(&root.join(CONNECTION), |data| {
        let saved: Legacy<'_> = serde_json::from_slice(data)?;
        Ok(!saved.relay_url.is_empty() && saved.native_lease.is_empty())
    }) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

pub(crate) fn remove_peer(root: &Path, fingerprint: &str) -> io::Result<()> {
    forget_if(&root.join(CONNECTION), |saved| {
        saved.native_lease.is_empty() && saved.fingerprint.eq_ignore_ascii_case(fingerprint)
    })
}

fn forget_if(path: &Path, matches: impl FnOnce(&Saved<'_>) -> bool) -> io::Result<()> {
    forget_bytes(path, |data| Ok(matches(&Saved::parse(data)?)))
}

fn forget_bytes(path: &Path, matches: impl FnOnce(&[u8]) -> io::Result<bool>) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let data = enrollment::unprotect(&file)?;
    if !matches(&data)? {
        return Err(changed());
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle and FILE_DISPOSITION_INFO remain valid through this synchronous call.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::addr_of!(disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) struct Published {
    root: PathBuf,
    lease: String,
    id: String,
    _active: File,
}
impl Drop for Published {
    fn drop(&mut self) {
        let _ = forget_matching(&self.root, &self.lease, &self.id);
    }
}

impl State {
    pub(super) fn forget(&self) {
        if let Ok(mut saved) = self.publication.lock() {
            saved.take();
        }
    }
}

impl Session {
    pub fn connection_id(&self) -> String {
        let state = self.state();
        identifier(&state.route.peer.fingerprint, &state.token)
    }
    pub fn is_android(&self) -> bool {
        self.state().route.peer.platform == "android"
    }
    pub fn target_id(&self) -> io::Result<String> {
        target(
            &self.connection_id(),
            self.is_android(),
            &self.latest_heartbeat()?,
        )
    }

    // A read that was in flight at disconnect must not return a result to
    // a later viewer. Check the encrypted file and its live owner together.
    pub fn check_attachment(&self, expected: &str) -> io::Result<()> {
        let state = self.state();
        if state.deadline.is_none() || self.target_id()? != expected {
            return Err(changed());
        }
        state.route.network.check()?;
        let root = &state.route.network.profile.root;
        let bytes = enrollment::read(&root.join(CONNECTION)).map_err(|_| changed())?;
        let saved = Saved::parse(&bytes)?;
        if !saved.matches(&self.connection_id()) {
            return Err(changed());
        }
        saved.require_image(root)?;
        state.check()
    }

    /// The caller must be the authenticated, visible owner. The active marker
    /// disappears if the process exits, including an unclean shutdown.
    pub fn save_connection(&self) -> io::Result<()> {
        let state = self.state();
        state.require_owner()?;
        state.route.network.check()?;
        let mut slot = state.publication.lock().map_err(|_| denied())?;
        state.require_owner()?;
        let profile = &state.route.network.profile;
        let peer = &state.route.peer;
        let id = self.connection_id();
        if let Some(active) = slot.as_ref() {
            let data = enrollment::read(&profile.root.join(CONNECTION))?;
            let saved = Saved::parse(&data)?;
            return if saved.matches(&id) && saved.native_lease == active.lease {
                saved.require_image(&profile.root)
            } else {
                Err(changed())
            };
        }
        let lease = uuid::Uuid::new_v4().simple().to_string();
        let marker = OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(lease_path(&profile.root, &lease)?)?;
        let origin = profile.origin.to_string();
        let relay = !peer.support_id.is_empty();
        let (direct, port) = if !peer.direct_host.is_empty() {
            (&peer.direct_host, peer.direct_port)
        } else {
            (&peer.host, peer.port)
        };
        let saved = Saved {
            fingerprint: &peer.fingerprint,
            token: &state.token,
            platform: &peer.platform,
            host: if relay { &peer.support_id } else { direct },
            port: if relay { 443 } else { port },
            relay_url: if relay { &origin } else { "" },
            direct_host: if relay { direct } else { "" },
            direct_port: if relay { port } else { 0 },
            wan_endpoint: None,
            native_lease: &lease,
            native_owner: enrollment::binary()?,
        };
        saved.peer(&profile.origin)?;
        let mut contents = Zeroizing::new(serde_json::to_vec(&saved)?);
        if let Err(e) = enrollment::save_grant(&profile.root, &mut contents) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
            let data = enrollment::read(&profile.root.join(CONNECTION))?;
            let old = Saved::parse(&data)?;
            // Only a dead native owner can be swept. Never replace a live
            // viewer's grant or infer liveness for a standalone client's file.
            if old.native_lease.is_empty()
                || lease_path(&profile.root, old.native_lease)?.try_exists()?
            {
                return Err(e);
            }
            forget_matching(
                &profile.root,
                old.native_lease,
                &identifier(old.fingerprint, old.token),
            )?;
            enrollment::save_grant(&profile.root, &mut contents)?;
        }
        *slot = Some(Published {
            root: profile.root.clone(),
            lease,
            id,
            _active: marker,
        });
        state.check()
    }
}

/// Public connection identities only. An empty workspace at the start of
/// a read must not silently become a newly selected device at dispatch.
#[derive(PartialEq, Eq)]
pub enum CliGrant {
    Missing,
    Saved(String),
    Viewer(String),
}

impl Controller {
    pub fn cli_grant(root: &Path) -> io::Result<CliGrant> {
        match Self::connection_owner(root)? {
            None => Ok(CliGrant::Missing),
            Some((image, id)) if image.is_empty() => Ok(CliGrant::Saved(id)),
            Some((image, id)) if image == enrollment::binary()? => Ok(CliGrant::Viewer(id)),
            Some(_) => Err(denied()),
        }
    }

    /// Snapshot the viewer identity before a potentially blocking request
    /// read. Attachment still validates the live lease and target separately.
    pub fn native_connection_id(root: &Path) -> io::Result<Option<String>> {
        match Self::cli_grant(root)? {
            CliGrant::Viewer(id) => Ok(Some(id)),
            _ => Ok(None),
        }
    }

    /// Only the two public identifiers are used to route a CLI request.
    /// Never substitute the owner's hash for the current executable's hash.
    pub fn native_viewer(root: &Path) -> io::Result<Option<(String, String)>> {
        Ok(Self::connection_owner(root)?.filter(|(image, _)| !image.is_empty()))
    }

    fn connection_owner(root: &Path) -> io::Result<Option<(String, String)>> {
        match enrollment::read(&root.join(CONNECTION)) {
            Ok(raw) => {
                let saved = Saved::parse(&raw)?;
                if !saved.native_lease.is_empty() {
                    saved.live_viewer(root)?;
                }
                Ok(Some((
                    saved.native_owner.to_owned(),
                    identifier(saved.fingerprint, saved.token),
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Do not contact a replacement viewer if the CLI has been waiting
    /// for an operator to finish supplying a diagnostic request.
    pub fn attach_native_diagnostic(
        &self,
        expected_connection: &str,
        expected: &str,
        budget: Duration,
    ) -> io::Result<Session> {
        if budget.is_zero() || budget > Duration::from_secs(300) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let deadline = Instant::now() + budget;
        self.network.check()?;
        let root = &self.network.profile.root;
        let data = enrollment::read(&root.join(CONNECTION))?;
        let saved = Saved::parse(&data)?;
        let peer = saved.peer(&self.network.profile.origin)?;
        let id = identifier(saved.fingerprint, saved.token);
        if expected_connection != id {
            return Err(changed());
        }
        if !expected.is_empty()
            && !expected
                .split_once('.')
                .is_some_and(|(prefix, suffix)| prefix == id && is_hex(suffix, 64))
        {
            return Err(changed());
        }
        if saved.native_lease.is_empty() {
            return Err(super::active_session());
        }
        saved.require_image(root)?;
        let route = Route::new(self.network.clone(), peer);
        let session = self.activate(
            route,
            Zeroizing::new(saved.token.to_owned()),
            "",
            Some(deadline),
            &AtomicBool::new(false),
        )?;
        let target = session.target_id()?;
        if !expected.is_empty() && expected != target {
            return Err(changed());
        }
        let current = enrollment::read(&root.join(CONNECTION))?;
        let current = Saved::parse(&current)?;
        if !current.matches(&id) || current.native_lease != saved.native_lease {
            return Err(changed());
        }
        current.require_image(root)?;
        Ok(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn target_is_bound_to_login_and_process_even_when_the_grant_survives() {
        let mut data = json!({"processId":12,"session":{"startedUtc":"2026-01-02T03:04:05.1234567+00:00"},"desktopGeneration":4,"machine":"phone"});
        let first = target("id", false, &data).unwrap();
        assert_eq!(
            first,
            format!("id.{}", digest("12|2026-01-02T03:04:05.1234567+00:00|4"))
        );
        data["desktopGeneration"] = 5.into();
        assert_ne!(target("id", false, &data).unwrap(), first);
        data["desktopGeneration"] = "5".into();
        assert!(target("id", false, &data).is_err());
        assert_eq!(
            target("id", true, &data).unwrap(),
            format!("id.{}", digest("android|phone"))
        );
    }
    #[test]
    fn grant_publication_cannot_replace_or_delete_another_viewer() {
        let root = std::env::temp_dir().join(format!("rd-controller-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let fp = "A".repeat(64);
        let token = "B".repeat(64);
        let lease = "C".repeat(32);
        let marker_path = lease_path(&root, &lease).unwrap();
        assert!(matches!(
            Controller::cli_grant(&root).unwrap(),
            CliGrant::Missing
        ));
        let marker = OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&marker_path)
            .unwrap();
        assert!(marker_path.try_exists().unwrap());
        let mut record =
            json!({"host":"192.0.2.3","port":1,"fingerprint":fp,"token":token,"nativeLease":lease});
        let unknown = serde_json::to_vec(&record).unwrap();
        assert!(Saved::parse(&unknown).unwrap().live_viewer(&root).is_err());
        record["nativeOwner"] = json!("01".repeat(32));
        let mut other = serde_json::to_vec(&record).unwrap();
        enrollment::save_grant(&root, &mut other).unwrap();
        assert_eq!(
            Controller::native_viewer(&root).unwrap().unwrap().0,
            "01".repeat(32)
        );
        assert!(Controller::native_connection_id(&root).is_err());
        forget_matching(&root, &lease, &identifier(&fp, &token)).unwrap();
        record["nativeOwner"] = enrollment::binary().unwrap().into();
        let mut data = serde_json::to_vec(&record).unwrap();
        enrollment::save_grant(&root, &mut data).unwrap();
        assert!(
            matches!(Controller::cli_grant(&root).unwrap(), CliGrant::Viewer(id) if id == identifier(&fp, &token))
        );
        let failure = crate::SavedClient::load(&root.join(CONNECTION), None)
            .err()
            .unwrap();
        assert_eq!(failure.kind(), io::ErrorKind::PermissionDenied);
        assert!(failure.to_string().contains("viewer"));
        assert!(remove_unleased(&root.join(CONNECTION)).is_err());
        assert!(enrollment::save_pair(&root.join(CONNECTION), &data).is_err());
        assert_eq!(
            Controller::native_connection_id(&root).unwrap(),
            Some(identifier(&fp, &token))
        );
        assert_eq!(
            enrollment::save_grant(&root, &mut data).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(forget_matching(&root, &lease, "not-this-grant").is_err());
        assert_eq!(*enrollment::read(&root.join(CONNECTION)).unwrap(), data);
        forget_matching(&root, &lease, &identifier(&fp, &token)).unwrap();
        drop(marker);
        assert!(!marker_path.try_exists().unwrap());
        assert!(Saved::parse(&data).unwrap().live_viewer(&root).is_err());
        assert!(matches!(
            Controller::cli_grant(&root).unwrap(),
            CliGrant::Missing
        ));
        let mut managed = serde_json::to_vec(
            &json!({"host":"192.0.2.3","port":1,"fingerprint":fp,"token":token}),
        )
        .unwrap();
        enrollment::save_grant(&root, &mut managed).unwrap();
        enrollment::save_pair(&root.join(CONNECTION), &managed).unwrap();
        assert!(
            matches!(Controller::cli_grant(&root).unwrap(), CliGrant::Saved(id) if id == identifier(&fp, &token))
        );
        assert!(Controller::native_viewer(&root).unwrap().is_none());
        assert!(remove_peer(&root, &"C".repeat(64)).is_err());
        remove_peer(&root, &fp).unwrap();
        assert!(!root.join(CONNECTION).try_exists().unwrap());
        // Windows may briefly retain the delete-pending directory entry.
        std::fs::remove_dir(&root)
            .or_else(|e| {
                if e.kind() != io::ErrorKind::DirectoryNotEmpty {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(100));
                std::fs::remove_dir(&root)
            })
            .unwrap();
    }
}
