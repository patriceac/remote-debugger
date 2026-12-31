//! Verify the original user's profile and TLS readiness without starting the
//! receiver, changing a grant or broadcasting an invitation.
use super::{Controller, status, validate_network};
use rand_core::{OsRng, RngCore};
use std::{io, net::Ipv4Addr, path::Path};
use std::{
    io::Read,
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream, UdpSocket},
};

pub(crate) fn check_upgrade(root: &Path, profile: Option<&str>) -> io::Result<i32> {
    let deadline = Instant::now() + Duration::from_secs(90);
    let service = status(&|| Instant::now() >= deadline)?;
    if service["identityVerified"] != true
        || service["available"] != true
        || service["serviceVersion"]
            .as_str()
            .and_then(|v| rd_update_job::version(v).ok())
            != Some(rd_update_job::version(env!("CARGO_PKG_VERSION"))?)
    {
        return Err(io::Error::other(
            "The candidate support service did not pass its readiness check.",
        ));
    }
    if let Some(path) = profile {
        let mut bytes = Vec::new();
        rd_update_job::pin_file(Path::new(path))?
            .take(16385)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 16384 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        validate_network(root, &serde_json::from_slice(&bytes)?)?;
    }
    if !requires_probe(root)? {
        return Ok(0);
    }
    let pfx = rd_controller::read_protected(&root.join("identity.pfx.dpapi"))?;
    let identity = rd_device_proof::Identity::from_pfx(&pfx)?;
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or(io::ErrorKind::TimedOut)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::time::timeout(remaining, probe(&pfx, identity.fingerprint(), 45832, 45833))
                .await
                .map_err(|_| io::ErrorKind::TimedOut)?
        })?;
    Ok(0)
}

fn requires_probe(root: &Path) -> io::Result<bool> {
    let settings = Controller::network_settings(root)?;
    if let Some(settings) = &settings {
        rd_controller::device_fingerprint(root)?;
        let id = settings["securityId"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidData)?;
        if root
            .join(format!("removed-{}.dpapi", id.to_ascii_lowercase()))
            .try_exists()?
        {
            return Ok(false);
        }
    }
    if rd_controller::is_admin(root) && !rd_desktop::support_preference(root)
        || root.join("internet.pending.rdrelay").try_exists()?
    {
        return Ok(false);
    }
    root.join("identity.pfx.dpapi").try_exists()
}

async fn probe(pfx: &[u8], fingerprint: &str, port: u16, discovery: u16) -> io::Result<()> {
    let _udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, discovery)).await?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let socket = TcpStream::connect(listener.local_addr()?).await?;
    let (accepted, address) = listener.accept().await?;
    if socket.local_addr()? != address {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let identity = native_tls::Identity::from_pkcs12(pfx, "").map_err(io::Error::other)?;
    let acceptor = native_tls::TlsAcceptor::builder(identity)
        .min_protocol_version(Some(native_tls::Protocol::Tlsv12))
        .build()
        .map_err(io::Error::other)?;
    let acceptor = tokio_native_tls::TlsAcceptor::from(acceptor);
    let mut challenge = [0; 16];
    OsRng
        .try_fill_bytes(&mut challenge)
        .map_err(|_| io::ErrorKind::Other)?;
    let send = async {
        let mut tls = acceptor.accept(accepted).await.map_err(io::Error::other)?;
        tls.write_all(&challenge).await?;
        tls.flush().await
    };
    let (_, received) = tokio::try_join!(
        send,
        rd_controller::receive_local_probe(socket, fingerprint)
    )?;
    if received != challenge {
        return Err(io::Error::other("The candidate TLS check failed."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_never_creates_a_profile_or_repairs_a_broken_identity() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        assert!(!requires_probe(root)?);
        assert!(std::fs::read_dir(root)?.next().is_none());
        let settings = serde_json::json!({"relayUrl":"https://example.test",
            "securityId":"a".repeat(32),"groupId":"b".repeat(64)});
        Controller::save_network_settings(root, &settings)?;
        assert!(requires_probe(root).is_err());
        let path = root.join("identity.pfx.dpapi");
        std::fs::write(&path, b"broken")?;
        assert!(Controller::ensure_identity(root).is_err());
        assert_eq!(std::fs::read(path)?, b"broken");
        Ok(())
    }
}
