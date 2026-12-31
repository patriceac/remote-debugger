//! Shared receiver profile. The application owns the TCP listener and each
//! session. This layer only authenticates tickets, membership and relay traffic.
use crate::{
    Channel, Enrollment, Event, PORT, StartError, discovery,
    profile::is_hex,
    relay::{self, Network},
    watch,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_device_proof::Identity;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, mpsc::SyncSender},
};
use tokio::net::UdpSocket;

const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;

fn error(reason: StartError) -> io::Error {
    match reason {
        StartError::Io(e) => e,
        StartError::Missing => io::ErrorKind::NotFound.into(),
        StartError::Invalid => io::ErrorKind::InvalidData.into(),
        _ => DENIED.into(),
    }
}

fn identifier(value: &str) -> io::Result<&str> {
    if !is_hex(value, 64) || value.bytes().any(|c| c.is_ascii_lowercase()) {
        return Err(DENIED.into());
    }
    Ok(value)
}

fn payload(mut data: Value, mobile_key: Option<&str>) -> io::Result<Vec<u8>> {
    data["mobile"] = mobile_key.is_some().into();
    if let Some(key) = mobile_key {
        discovery::public_key(key).ok_or(DENIED)?;
        let bytes = STANDARD.decode(key).map_err(|_| DENIED)?;
        data["controllerKeySha256"] = format!("{:X}", Sha256::digest(bytes)).into();
    }
    Ok(serde_json::to_vec(&data)?)
}

fn controller(reply: &[u8]) -> io::Result<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Reply {
        controller_fingerprint: String,
    }
    let reply: Reply = serde_json::from_slice(reply).map_err(|_| DENIED)?;
    identifier(&reply.controller_fingerprint)?;
    Ok(reply.controller_fingerprint)
}

pub struct Profile {
    enrollment: Enrollment,
    network: Network,
}

impl Profile {
    /// None is read-only. Some(resume) is an explicit desktop start. A trial
    /// keeps the old invitation until the rollback decision is durable.
    pub fn desktop(root: &Path, start: Option<bool>, marker: PathBuf) -> io::Result<Option<Self>> {
        let start = start.map(|resume| resume || relay::trial_pending(&marker));
        match Enrollment::desktop(root, start) {
            Ok(enrollment) => Ok(Some(Self {
                enrollment,
                network: Network::with_marker(marker)?,
            })),
            Err(StartError::Missing) => Ok(None),
            Err(reason) => Err(error(reason)),
        }
    }

    pub fn machine(root: &Path, registered_sid: &str, marker: PathBuf) -> io::Result<Self> {
        Ok(Self {
            enrollment: Enrollment::load(root, registered_sid).map_err(error)?,
            network: Network::with_marker(marker)?,
        })
    }

    pub fn identity(&self) -> Arc<Identity> {
        self.enrollment.identity.clone()
    }

    pub fn group(&self) -> &str {
        &self.enrollment.group_id
    }

    pub fn support_id(&self) -> String {
        self.enrollment.support_id()
    }

    pub fn sharing_scope(&self) -> &str {
        &self.enrollment.sharing_scope
    }

    pub fn current(&self) -> bool {
        self.enrollment.changed().is_none()
    }

    fn require_current(&self) -> io::Result<()> {
        self.current().then_some(()).ok_or_else(|| DENIED.into())
    }

    pub async fn accept(&self, ticket: &str, mobile_key: Option<&str>) -> io::Result<String> {
        self.require_current()?;
        let body = payload(json!({"ticket":identifier(ticket)?}), mobile_key)?;
        let (status, reply) = self
            .network
            .post(&self.enrollment, "/v1/accept", body)
            .await?;
        self.require_current()?;
        if status != 200 {
            return Err(DENIED.into());
        }
        controller(&reply)
    }

    pub async fn check(&self, controller: &str, mobile_key: Option<&str>) -> io::Result<u16> {
        self.require_current()?;
        let body = payload(
            json!({
                "fingerprint": self.enrollment.identity.fingerprint(),
                "controllerFingerprint": identifier(controller)?,
            }),
            mobile_key,
        )?;
        let (status, _) = self
            .network
            .post(&self.enrollment, "/v1/access", body)
            .await?;
        self.require_current()?;
        if status == 410 {
            self.enrollment.revoked_by_relay();
        }
        Ok(status)
    }

    pub async fn channel(&self, id: &str) -> io::Result<Channel> {
        self.require_current()?;
        let channel = self.network.channel(&self.enrollment, id).await?;
        self.require_current()?;
        Ok(channel)
    }

    /// LAN is opt-in. The relay can stay available when only loopback is
    /// allowed locally or when the UDP port is owned by another user.
    pub async fn listen(&self, events: SyncSender<Event>, lan: bool) {
        let profile = &self.enrollment;
        let discovery = async {
            if lan && let Ok(udp) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT + 1)).await {
                let _ = discovery::serve(udp, &self.network, profile).await;
            }
            std::future::pending::<()>().await;
        };
        let reason = if self.current() {
            let _ = events.try_send(Event::Ready);
            tokio::select! {
                biased;
                changed = watch(profile) => Some(changed),
                _ = self.network.until_revoked(profile, &events) => Some(profile.revoked_by_relay()),
                _ = discovery => None,
            }
        } else {
            profile.changed()
        };
        if let Some(reason) = reason {
            let _ = events.try_send(reason);
        }
        let _ = events.try_send(Event::Stopped);
    }
}

#[test]
fn ticket_binding_requires_canonical_hashes_and_a_valid_mobile_key() {
    let hash = "A".repeat(64);
    let response = |v: &str| serde_json::to_vec(&json!({"controllerFingerprint":v})).unwrap();
    assert_eq!(controller(&response(&hash)).unwrap(), hash);
    for invalid in ["a".repeat(64), "A".repeat(63), "G".repeat(64)] {
        assert!(controller(&response(&invalid)).is_err());
    }
    assert!(controller(br#"{"controllerFingerprint":null}"#).is_err());
    assert!(payload(json!({}), Some("invalid")).is_err());
    let desktop = payload(json!({"ticket":hash}), None).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&desktop).unwrap(),
        json!({"ticket":hash,"mobile":false})
    );
}
