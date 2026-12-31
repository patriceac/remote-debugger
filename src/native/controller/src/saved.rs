//! Saved CLI grants are bound to the signed caller's actual executable.
//! They cannot be used to attach to an active viewer or to start pairing.
use super::{
    Controller, denied, enrollment, invalid,
    relay::expired,
    session::{cancelled, grant},
    transport::{Channel, Route},
    wire,
};
pub(crate) use crate::session::grant::{Saved, remove_peer, remove_unleased};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, absolute},
    sync::atomic::{AtomicBool, AtomicI64, Ordering},
    time::Duration,
};
use tokio::time::timeout;
use zeroize::Zeroizing;
mod media;
pub use media::SavedFrames;

const WINDOWS: i32 = 1;
const ANDROID: i32 = 2;
const NEEDS_UPDATE: i32 = 4;
const SHUTDOWN: i32 = 8;
const PERSISTENT: i32 = 16;

pub fn inspect_heartbeat(reply: &Value) -> i32 {
    if !reply.is_object()
        || !matches!(reply["platform"], Value::Null | Value::String(_))
        || !matches!(reply["error"], Value::Null | Value::String(_))
    {
        return -1;
    }
    let mut flags = if reply["persistent"] == true {
        PERSISTENT
    } else {
        0
    };
    if reply["shuttingDown"] == true || reply["error"] == "device_shutting_down" {
        flags |= SHUTDOWN;
    }
    let session = &reply["session"];
    if session["connected"] == true {
        if reply["platform"] == "android" {
            if session["ready"] == true {
                flags |= ANDROID;
            }
        } else if session.get("ready").map_or_else(
            || session["state"].is_null() || session["state"] == "connected",
            |ready| ready == true,
        ) {
            flags |= WINDOWS;
        } else if session["state"] == "synchronizing" && reply["binaryMatched"] == false {
            flags |= NEEDS_UPDATE;
        }
    }
    flags
}

fn checked_report(data: &Value) -> io::Result<i32> {
    match inspect_heartbeat(data) {
        -1 => Err(invalid("Invalid heartbeat reply.")),
        flags if flags & SHUTDOWN != 0 => Err(wire::shutdown()),
        flags => Ok(flags),
    }
}

/// A worker loads exactly one protected grant per command. No detached tasks,
/// automatic retries or viewer-owned listener are used by this transport.
pub struct SavedClient {
    controller: Controller,
    route: Route,
    token: Zeroizing<String>,
    generation: AtomicI64,
}

impl SavedClient {
    pub fn load(config: &Path, worker_root: Option<&Path>) -> io::Result<Self> {
        let config = absolute(config)?;
        // Validate scoped worker access before reading any connection.
        let open = |root: &Path| Controller::open_desktop(root).map_err(|_| denied());
        let worker = worker_root.map(|root| open(&absolute(root)?)).transpose()?;
        let raw = enrollment::read(&config)?;
        let saved = Saved::parse(&raw)?;
        if !saved.native_lease.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "This support session belongs to the native Remote Debugger viewer.",
            ));
        }
        let controller = match worker {
            Some(controller) => controller,
            None => open(config.parent().ok_or_else(denied)?)?,
        };
        let peer = saved.peer(&controller.network.profile.origin)?;
        let route = Route::from_saved(controller.network.clone(), peer, saved.wan_endpoint)?;
        Ok(Self {
            controller,
            route,
            token: Zeroizing::new(saved.token.into()),
            generation: AtomicI64::default(),
        })
    }

    fn fingerprint(&self) -> &str {
        &self.route.peer.fingerprint
    }

    pub fn connection_id(&self) -> String {
        grant::identifier(self.fingerprint(), &self.token)
    }

    pub fn is_android(&self) -> bool {
        self.route.peer.platform == "android"
    }

    pub fn target_id(&self, heartbeat: &Value) -> io::Result<String> {
        grant::target(&self.connection_id(), self.is_android(), heartbeat)
    }

    fn desktop_generation(&self) -> i64 {
        self.generation.load(Ordering::Acquire)
    }

    fn run<T>(
        &self,
        cancel: &AtomicBool,
        future: impl Future<Output = io::Result<T>>,
    ) -> io::Result<T> {
        self.controller.runtime.block_on(async {
            tokio::select! {
                biased;
                _ = cancelled(cancel) => Err(io::ErrorKind::Interrupted.into()),
                error = self.route.watch() => Err(error),
                result = future => result,
            }
        })
    }

    async fn open(&self) -> io::Result<Channel> {
        self.route.open(false).await.map(|(channel, _)| channel)
    }

    fn request<'a>(
        &'a self,
        op: &'a str,
        args: Value,
        seconds: impl Into<i64>,
    ) -> io::Result<wire::Request<'a>> {
        let mut request = wire::Request::new(op, &self.token, enrollment::binary()?, args, seconds);
        request.desktop_generation = self.desktop_generation();
        Ok(request)
    }

    // One exchange per socket keeps forwarded desktop commands separate from
    // service-owned calls. Only routing before the write may try a fallback.
    async fn rpc(
        &self,
        op: &str,
        args: Value,
        seconds: i64,
        id: Option<&str>,
        input: bool,
    ) -> io::Result<Value> {
        let budget = seconds.clamp(1, 300) as u64 + if input { 0 } else { 15 };
        timeout(Duration::from_secs(budget), async {
            let mut channel = self.open().await?;
            let mut args = args;
            if input {
                let open = self.request("ui.input.open", json!({}), seconds)?;
                wire::send(&mut channel, &open).await?;
                let ready = wire::reply(&mut channel, &open.id).await?;
                if args["kind"] == "batch" && ready["inputBatches"] != true {
                    // Older phones require each key transition on this same
                    // socket. Stop on the first failure without replaying it.
                    let Value::Array(mut events) = args["events"].take() else {
                        return Err(invalid("Invalid input batch."));
                    };
                    args = events.pop().ok_or_else(|| invalid("Empty input batch."))?;
                    for event in events {
                        let item = self.request(op, event, seconds)?;
                        wire::send(&mut channel, &item).await?;
                        let result = wire::raw_reply(&mut channel, &item.id).await?;
                        if result["ok"] != true {
                            return Ok(result);
                        }
                    }
                }
            }
            let mut request = self.request(op, args, seconds)?;
            if let Some(id) = id {
                id.clone_into(&mut request.id);
            }
            wire::send(&mut channel, &request).await?;
            wire::raw_reply(&mut channel, &request.id).await
        })
        .await
        .map_err(expired)?
    }

    async fn exchange(&self, op: &str, args: Value, seconds: u32) -> io::Result<Value> {
        wire::require(self.rpc(op, args, seconds.into(), None, false).await?)
    }

    pub fn invoke(
        &self,
        op: &str,
        args: Value,
        seconds: u32,
        cancel: &AtomicBool,
    ) -> io::Result<Value> {
        self.run(cancel, self.exchange(op, args, seconds))
    }

    pub fn heartbeat(
        &self,
        operation: &str,
        args: &Value,
        cancel: &AtomicBool,
    ) -> io::Result<Value> {
        let data = self.invoke("session.heartbeat", json!({}), 5, cancel)?;
        let flags = checked_report(&data)?;
        require_options(&data, operation, args)?;
        let android = self.is_android();
        if !android {
            crate::ToolAvailability::from_heartbeat(&data).require(operation)?;
        }
        let compatible = flags & (if android { ANDROID } else { WINDOWS }) != 0;
        Ok(
            json!({"compatible":compatible,"android":android,"legacy":!android && flags & NEEDS_UPDATE != 0}),
        )
    }

    pub fn call(
        &self,
        op: &str,
        args: Value,
        id: &str,
        seconds: i32,
        cancel: &AtomicBool,
    ) -> io::Result<Value> {
        self.run(cancel, self.rpc(op, args, seconds.into(), Some(id), false))
    }

    pub fn connected_call(
        &self,
        op: &str,
        args: Value,
        id: &str,
        seconds: i32,
        cancel: &AtomicBool,
    ) -> io::Result<Value> {
        if op == "ui.input" {
            // Only the Android connected interface exposes these operations.
            if !self.is_android() {
                return Err(denied());
            }
            return self.run(cancel, self.rpc(op, args, seconds.into(), Some(id), true));
        }
        let reply = self.call(op, args, id, seconds, cancel)?;
        if op == "session.heartbeat" && reply["ok"] == true {
            let data = &reply["data"];
            let flags = checked_report(data)?;
            if !self.is_android() && flags & WINDOWS != 0 {
                let generation = data["desktopGeneration"].as_i64().unwrap_or_default();
                if generation < 0 {
                    return Err(invalid("Invalid desktop generation."));
                }
                self.generation.store(generation, Ordering::Release);
            }
        }
        Ok(reply)
    }
}

// Older clients silently discard unknown diagnostic options. Never report
// their unfiltered result as a successful assertion or an observation.
fn require_options(report: &Value, operation: &str, args: &Value) -> io::Result<()> {
    let fields = match operation {
        "ui.inspect" => "uiInspectionFiltersAvailable",
        "process.info" => "processObservationAvailable",
        _ => return Ok(()),
    };
    if report[fields] != true
        && args
            .as_object()
            .is_some_and(|v| v.keys().any(|k| k != "pid"))
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This receiver does not support the requested diagnostic options.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn older_receivers_cannot_silently_ignore_new_diagnostic_options() {
        let legacy = json!({});
        let modern =
            json!({"processObservationAvailable":true,"uiInspectionFiltersAvailable":true});
        for (op, args) in [
            ("ui.inspect", json!({"pid":1,"name":"Save"})),
            ("process.info", json!({"pid":1,"observeSeconds":2})),
        ] {
            assert!(require_options(&legacy, op, &json!({"pid":1})).is_ok());
            assert!(require_options(&legacy, op, &args).is_err());
            assert!(require_options(&modern, op, &args).is_ok());
        }
    }
    #[test]
    fn ready_requires_the_correct_platform_and_legacy_requires_an_explicit_mismatch() {
        let mut reply = json!({"session":{"connected":true}});
        assert_eq!(inspect_heartbeat(&reply), WINDOWS);
        assert_eq!(
            inspect_heartbeat(&json!({"platform":42,"session":{"connected":true}})),
            -1
        );
        reply["session"]["state"] = json!("synchronizing");
        assert_eq!(inspect_heartbeat(&reply), 0);
        reply["binaryMatched"] = json!(false);
        assert_eq!(inspect_heartbeat(&reply), NEEDS_UPDATE);
        reply["platform"] = json!("android");
        assert_eq!(inspect_heartbeat(&reply), 0);
        reply["session"]["ready"] = json!(true);
        assert_eq!(inspect_heartbeat(&reply), ANDROID);
        assert_eq!(
            inspect_heartbeat(&json!({"error":"device_shutting_down"})),
            SHUTDOWN
        );
    }

    #[test]
    fn saved_cli_grants_reject_cross_profile_relay_routes() -> io::Result<()> {
        let value = json!({"host":"RD-1234-5678-90AB-CDEF","port":443,
            "fingerprint":"A".repeat(64),"token":"B".repeat(64),
            "relayUrl":"https://example.test"});
        let data = serde_json::to_vec(&value)?;
        let saved = Saved::parse(&data)?;
        assert!(saved.peer(&"https://other.test".parse().unwrap()).is_err());
        assert!(
            saved
                .peer(&"https://example.test/".parse().unwrap())
                .is_ok()
        );
        Ok(())
    }
}
