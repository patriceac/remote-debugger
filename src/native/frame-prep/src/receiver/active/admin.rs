//! An inventory read or a request to check the enrolled update feed does
//! not create a support session. Each requires a fresh proof on this socket.
use super::{
    protocol::{failed, hash, reply, text},
    *,
};
use crate::{cli_platform, identity, update_client};
use rand_core::{OsRng, RngCore};
use rd_controller::wire;
use rd_update_job::{digest, storage::Paths};

fn permitted(op: &str, request: &Value, windows: bool) -> bool {
    windows
        && matches!(op, "admin.inspect" | "admin.checkNow")
        && request["token"] == ""
        && request.get("desktopGeneration").is_none_or(|v| v == 0)
        && request.get("signInDesktop").is_none_or(|v| v == false)
        && request["args"].as_object().is_some_and(|args| {
            args.iter().all(|(k, v)| {
                v.is_boolean()
                    && matches!(
                        (op, k.as_str()),
                        ("admin.inspect", "versionOnly") | ("admin.checkNow", "checkProof")
                    )
            })
        })
}

impl Live {
    pub(super) async fn admin<S: AsyncRead + AsyncWrite + Unpin + Send>(
        self: &Arc<Self>,
        stream: &mut S,
        peer: &tls::Controller,
        request: &Value,
        id: &str,
        op: &str,
    ) -> io::Result<()> {
        let start = time::OffsetDateTime::now_utc();
        let outcome=limited(timeout(Duration::from_secs(30),async{
            let current=||self.permitted() && !self.screen_only && active_user();
            if !permitted(op,request,peer.mobile().is_none()) || !current(){return Err(DENIED.into())}
            let binary=hash(&request["binarySha256"])?;
            let mut random=[0u8;32];
            OsRng.try_fill_bytes(&mut random).map_err(|_|io::ErrorKind::Other)?;
            let nonce=digest(&random[..])?;
            wire::send(stream,&reply(id,json!({"nonce":nonce}))).await?;
            let proof=wire::read(stream).await?;
            if !current() || !identity::admin_proof(&nonce,&self.fingerprint,op,binary,text(&proof,"authorization",88)?) {
                return Err(DENIED.into())
            }
            if let Some(profile)=&self.private{
                profile.accept(hash(&proof["ticket"])?,None).await?;
            }
            if !current(){return Err(DENIED.into())}
            if op=="admin.inspect"{
                let live=self.clone();
                let version_only=request["args"]["versionOnly"]==true;
                let snapshot=tokio::task::spawn_blocking(move||{
                    let active=||live.permitted() && active_user();
                    if version_only {maintenance::snapshot(&live.root,active)}
                    else {maintenance::read(&live.root,"update.snapshot",&json!({}),active)}
                }).await.map_err(io::Error::other)??;
                if !current(){return Err(DENIED.into())}
                let busy=self.state().grant.is_some();
                let updating=snapshot["transaction"]["active"]==true;
                return Ok(json!({"canCheckNow":snapshot["independentUpdater"]==true && self.private.is_some() && !updating,
                    "snapshot":snapshot,"busy":busy,"serviceOwned":self.registered,"desktopAttached":true,
                    "desktopReady":true,"receiverMode":"desktop","updating":updating,"reclaimable":false,
                    "allWindowsUsers":false,
                    "fingerprint":self.fingerprint,"computer":rd_local_api::machine_name()?}))
            }
            let _slot=self.pairing.try_acquire().map_err(|_|DENIED)?;
            if self.private.is_none() || self.state().grant.is_some() ||
                tokio::task::spawn_blocking(cli_platform::replacement_pending).await.map_err(io::Error::other)?? ||
                !current(){return Err(DENIED.into())}
            let data=if Paths::system()?.config().try_exists()? {
                let live=self.clone();
                tokio::task::spawn_blocking(move||cli_platform::broker_call("updater.checkNow",json!({}),10,
                    &||!live.permitted() || !active_user())).await.map_err(io::Error::other)??
            } else if request["args"]["checkProof"]==true {
                limited(timeout(Duration::from_secs(10),update_client::check(stream,id,binary,current)).await)?
            } else {return Err(DENIED.into())};
            if !current() || data["requested"]!=true{return Err(DENIED.into())}
            Ok(json!({"requested":true}))
        }).await);
        let response = match outcome {
            Ok(data) => {
                let _ = history::record(&self.root, request, start, true, None);
                reply(id, data)
            }
            Err(_) => failed(
                id,
                "admin_rejected",
                "This device is unavailable for that request.",
            ),
        };
        limited(timeout(Duration::from_secs(3), wire::send(stream, &response)).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory_is_separate_from_a_grant_and_cannot_stage_a_replacement() {
        let mut req = json!({"args":{"versionOnly":true},"token":"","desktopGeneration":0});
        assert!(permitted("admin.inspect", &req, true));
        assert!(!permitted("admin.inspect", &req, false));
        assert!(!permitted("admin.checkNow", &req, true));
        req["args"] = json!({"checkProof":true});
        assert!(permitted("admin.checkNow", &req, true));
        req["args"] = json!({"file":"x"});
        assert!(!permitted("admin.checkNow", &req, true));
        req["args"] = json!({});
        assert!(!permitted("admin.connect", &req, true));
        req["token"] = "a".repeat(64).into();
        assert!(!permitted("admin.inspect", &req, true));
    }
}
