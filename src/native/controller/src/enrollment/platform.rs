//! Controller-scoped CLI operations. A missing profile permits LAN mode only
//! while an enrolled authority is present. A broken or revoked profile fails closed.
use super::*;
use crate::{Controller, discovery::QUERY, transport::client_config, wire};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};

fn profile(root: &Path) -> io::Result<Option<Internet>> {
    if !root.is_absolute() {
        return Err(denied());
    }
    let path = root.join("internet.dpapi");
    if !path.try_exists()? {
        return Ok(None);
    }
    let profile: Internet = serde_json::from_slice(&read(&path)?)?;
    profile.origin()?;
    Ok(Some(profile))
}

fn enrolled(report: &Value, fingerprint: &str, updater: &str) -> bool {
    report.as_array().is_some_and(|rows| {
        rows.iter()
            .any(|r| r["fingerprint"] == fingerprint && r["updater"] == updater)
    })
}

fn authority(root: &Path) -> io::Result<SigningKey> {
    if !root.is_absolute() || root.join("internet.dpapi").try_exists()? {
        return Err(denied());
    }
    Ok(SigningKey::from(controller_key(root)?))
}

impl Controller {
    /// Only a removed device may rotate its identity here. This does not
    /// enroll or authorize it. A controller still has to approve the new pin.
    pub fn reactivate(
        root: &Path,
        expected: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        let Some(current) = profile(root)? else {
            return if expected.is_some() {
                Err(denied())
            } else {
                Ok(())
            };
        };
        if expected.is_some_and(|id| id != current.security_id) {
            return Err(denied());
        }
        let marker = current.marker(root);
        if !marker.try_exists()? {
            return Ok(());
        }
        let mut identity = rd_update_job::identity::receiver()?;
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !marker.try_exists()?
            || profile(root)?.is_none_or(|p| p.security_id != current.security_id)
        {
            return Err(denied());
        }
        // Keep the removal marker in place if any part of the rotation fails.
        save_protected(root, "identity.pfx.dpapi", &mut identity, false)?;
        remove_if_present(&root.join("internet-invitation.dpapi"))?;
        fs::remove_file(marker)
    }

    pub fn wake_from_profile(root: &Path, settings: crate::WakeSettings) -> io::Result<Value> {
        if !settings.helper_fingerprint.is_empty() {
            return Err(denied());
        }
        if root.join("internet.dpapi").try_exists()? {
            return Self::open(root)?.send_cli_wake(settings);
        }
        authority(root)?;
        let settings =
            crate::WakeSettings::new(&settings.mac_address, &settings.destination, settings.port)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Self::send_wake(&runtime, &settings, || authority(root).map(drop))
    }

    pub fn matches_active_profile(root: &Path, id: &str) -> io::Result<bool> {
        let Some(current) = profile(root)? else {
            return Ok(false);
        };
        Ok(current.security_id == id && !current.marker(root).try_exists()?)
    }

    /// The public installer profile contains no private keys or bearer data.
    pub fn signed_network_profile(root: &Path) -> io::Result<Value> {
        let p = profile(root)?.ok_or_else(|| invalid("A private profile is required."))?;
        if p.marker(root).try_exists()? {
            return Err(denied());
        }
        let message = admin_message(
            &digest(&p.security_id),
            &p.group_id,
            "setup.network",
            &digest(&p.relay_url),
        )?;
        let proof: Signature = SigningKey::from(controller_key(root)?).sign(message.as_bytes());
        Ok(
            json!({"format":"RemoteDebugger.Network.v1","relayUrl":p.relay_url,
            "securityId":p.security_id,"groupId":p.group_id,"signature":STANDARD.encode(proof.to_bytes())}),
        )
    }

    /// Check the local updater in the unfiltered status response. The normal
    /// fleet list intentionally excludes the controller's own identity.
    pub fn check_local_update(
        &self,
        updater: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Value> {
        self.check_role()?;
        let fingerprint = self.network.profile.fingerprint();
        if !is_hex(updater, 64) {
            return Err(invalid("Invalid local updater."));
        }
        let run = async {
            let report = self.network.update_reports().await?;
            self.check_role()?;
            if !enrolled(&report, fingerprint, updater) {
                return Err(io::Error::other("No matching local updater."));
            }
            // A self-check has no remote peer or alternate route. Pin this
            // machine's enrolled leaf and perform both challenges on one socket.
            let profile = &self.network.profile;
            let config = client_config(profile.key()?, fingerprint)?;
            let name = ServerName::try_from("RemoteDebugger").map_err(|_| denied())?;
            let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, 45832)).await?;
            let mut channel = TlsConnector::from(Arc::new(config))
                .connect(name, tcp)
                .await?;
            let image = binary()?;
            let sign = |nonce, target, operation| -> io::Result<String> {
                let message = admin_message(nonce, target, operation, image)?;
                let signature: Signature =
                    SigningKey::from(profile.key()?).sign(message.as_bytes());
                Ok(STANDARD.encode(signature.to_bytes()))
            };
            let request =
                wire::Request::new("admin.checkNow", "", image, json!({"checkProof":true}), 30);
            wire::send(&mut channel, &request).await?;
            let challenge = wire::reply(&mut channel, &request.id).await?;
            let nonce = challenge["nonce"].as_str().ok_or_else(denied)?;
            let ticket = self.network.ticket(Some(fingerprint)).await?;
            let authorization = sign(nonce, fingerprint, "admin.checkNow")?;
            wire::send(
                &mut channel,
                &json!({"authorization":authorization,"ticket":&*ticket}),
            )
            .await?;
            let reply = wire::reply(&mut channel, &request.id).await?;
            if let Some(nonce) = reply.get("checkNonce") {
                let proof = sign(
                    nonce.as_str().ok_or_else(denied)?,
                    updater,
                    "updater.checkNow",
                )?;
                wire::send(&mut channel, &proof).await?;
                return wire::reply(&mut channel, &request.id).await;
            }
            Ok(reply)
        };
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                _ = async { while !cancelled() { sleep(Duration::from_millis(20)).await; } } =>
                    Err(io::ErrorKind::Interrupted.into()),
                result = timeout(Duration::from_secs(30), run) =>
                    result.map_err(crate::relay::expired)?,
            }
        })
    }

    /// Pairing and LAN-only discovery use the same authenticated nonce
    /// exchange as the interactive client. Do not retry on a private failure.
    pub fn nearby(
        root: &Path,
        window: Duration,
        cancelled: &dyn Fn() -> bool,
        accept: impl FnMut(&Value, Ipv4Addr),
    ) -> io::Result<bool> {
        let controller = if root.join("internet.dpapi").try_exists()? {
            Some(Self::open(root)?)
        } else {
            authority(root)?;
            None
        };
        let ticket = controller
            .as_ref()
            .map(|c| c.runtime.block_on(c.network.ticket(None)))
            .transpose()?;
        let image = binary()?;
        let identity = digest(QUERY);
        crate::probe_lan(
            window,
            cancelled,
            |nonce| {
                let proof = if let Some(c) = &controller {
                    c.network
                        .profile
                        .sign(nonce, &identity, "support.discover", image)?
                } else {
                    let message = admin_message(nonce, &identity, "support.discover", image)?;
                    let proof: Signature = authority(root)?.sign(message.as_bytes());
                    STANDARD.encode(proof.to_bytes())
                };
                Ok(serde_json::to_vec(
                    &json!({"nonce":nonce,"binary":image,"proof":proof,
                "mobile":null,"discovery":ticket.as_deref()}),
                )?)
            },
            accept,
        )?;
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(c) = &controller {
            c.check_role()?
        } else {
            authority(root)?;
        }
        Ok(controller.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_check_requires_a_single_matching_enrollment() {
        let report = json!([{"fingerprint":"device","updater":"other"},
            {"fingerprint":"other","updater":"local"}]);
        assert!(!enrolled(&report, "device", "local"));
        assert!(enrolled(&report, "device", "other"));
    }
}
