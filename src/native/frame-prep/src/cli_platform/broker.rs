//! A status probe must reach the registered broker. Configuration files alone
//! cannot establish service health, and a pipe name alone cannot identify it.
use crate::service_control;
use rd_controller::wire;
use serde_json::{Value, json};
use std::{
    io,
    os::windows::io::AsRawHandle,
    path::Path,
    time::{Duration, Instant},
};
use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
    time::{sleep, timeout},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::Pipes::GetNamedPipeServerProcessId,
};

pub(super) async fn connect() -> io::Result<NamedPipeClient> {
    verified_pipe(r"\\.\pipe\RemoteDebugger.Support.v1").await
}

pub(crate) async fn update_check_pipe() -> io::Result<NamedPipeClient> {
    verified_pipe(r"\\.\pipe\RemoteDebugger.UpdateCheck.v1").await
}

async fn verified_pipe(name: &'static str) -> io::Result<NamedPipeClient> {
    loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)
        {
            Ok(pipe) => {
                let mut pid = 0;
                if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                service_control::inspect(false, pid)?;
                return Ok(pipe);
            }
            Err(error)
                if matches!(
                    error.raw_os_error().map(|n| n as u32),
                    Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
                ) =>
            {
                sleep(Duration::from_millis(25)).await
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn verify_service_pipe() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        timeout(Duration::from_secs(30), connect())
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
            .map(drop)
    })
}

pub(super) async fn call(
    pipe: &mut NamedPipeClient,
    operation: &str,
    args: Value,
    seconds: u32,
) -> io::Result<Value> {
    let id = rd_desktop_cli::request_id()?;
    let request = json!({"operation":operation,"token":"","id":id,
        "args":args,"timeoutSeconds":seconds});
    wire::send(pipe, &request).await?;
    let mut reply = wire::raw_reply(pipe, &id).await?;
    if reply["ok"] != true {
        let kind = if reply["error"] == "broker_identity_rejected" {
            io::ErrorKind::PermissionDenied
        } else {
            io::ErrorKind::Other
        };
        return Err(io::Error::new(
            kind,
            reply["message"]
                .as_str()
                .unwrap_or("Support service request failed.")
                .to_owned(),
        ));
    }
    Ok(reply["data"].take())
}

pub(crate) fn broker_call(
    operation: &str,
    args: Value,
    seconds: u32,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(seconds.into());
    let remaining = || {
        deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    };
    service_control::ensure_running(|delay| {
        if delay != 0 {
            std::thread::sleep(Duration::from_millis(delay.into()).min(remaining()?));
        }
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        remaining().map(drop)
    })?;
    exchange(operation, args, seconds, remaining()?, cancelled)
}

/// Read-only receiver queries never start, repair or provision a service.
pub(crate) fn broker_query(operation: &str, cancelled: &dyn Fn() -> bool) -> io::Result<Value> {
    let seconds = match operation {
        "platform.status" | "update.status" => 3,
        "maintenance.verifyRD" => 15,
        _ => return Err(io::ErrorKind::PermissionDenied.into()),
    };
    exchange(
        operation,
        json!({}),
        seconds,
        Duration::from_secs(seconds.into()),
        cancelled,
    )
}

fn exchange(
    operation: &str,
    args: Value,
    seconds: u32,
    budget: Duration,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Value> {
    let exchange = async {
        let mut pipe = connect().await?;
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        call(&mut pipe, operation, args, seconds).await
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        tokio::select! {
            biased;
            _ = async { while !cancelled() { sleep(Duration::from_millis(20)).await; } } =>
                Err(io::ErrorKind::Interrupted.into()),
            result = timeout(budget, exchange) =>
                result.map_err(|_| io::ErrorKind::TimedOut)?,
        }
    })
}

pub(crate) fn live_status(result: io::Result<Value>) -> io::Result<Value> {
    // Older authenticated brokers omit this field. Never override an explicit rejection.
    let data = match result.and_then(|data| {
        if data
            .get("identityVerified")
            .is_some_and(|verified| verified != true)
        {
            Err(io::ErrorKind::PermissionDenied.into())
        } else {
            Ok(data)
        }
    }) {
        Ok(data) => data,
        Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
        Err(error) => {
            let (availability, message) = if error.kind() == io::ErrorKind::PermissionDenied {
                (
                    "IdentityRejected",
                    "The installed broker rejected this executable identity. Reprovision from this signed application.",
                )
            } else {
                (
                    "ServiceStopped",
                    "The privileged local support service is installed but unavailable. Windows service status must be repaired or reprovisioned; no privileged action was performed.",
                )
            };
            return Ok(
                json!({"availability":availability,"provisioned":true,"available":false,
                "identityVerified":false,"firewallReady":false,"requiresAdministratorConsent":true,
                "message":format!("{message} {error}"),"registeredApplicationPath":null,
                "publisherThumbprint":null,"serviceVersion":null,"interactiveInputAvailable":false}),
            );
        }
    };
    let version = data["protocolVersion"].as_i64().unwrap_or_default();
    let ready = version == 1;
    let message = if ready {
        data["message"]
            .as_str()
            .unwrap_or("Privileged local support is ready.")
            .to_owned()
    } else {
        format!(
            "Support service protocol {version} is incompatible with this application (expected 1). Reprovision once as administrator."
        )
    };
    Ok(
        json!({"availability":if ready {"Ready"} else {"Incompatible"},"provisioned":true,
        "available":ready,"identityVerified":true,"firewallReady":ready && data["firewallReady"] == true,
        "requiresAdministratorConsent":!ready,"message":message,
        "registeredApplicationPath":data["registeredApplicationPath"],
        "publisherThumbprint":data["publisherThumbprint"],"serviceVersion":data["serviceVersion"],
        "interactiveInputAvailable":ready && data["interactiveInput"] == true}),
    )
}

pub(crate) fn status(cancelled: &dyn Fn() -> bool) -> io::Result<Value> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let (install, state) = rd_local_api::support_paths()?;
    let host = std::env::current_exe()?;
    if let Some(mut offline) = rd_desktop_cli::platform_preflight(&install, &state, &host) {
        return Ok(offline["status"].take());
    }
    live_status(broker_call("platform.status", json!({}), 75, cancelled))
}

pub(super) fn report(status: Value, apply: bool, state: &Path) -> io::Result<Value> {
    let provisioned = status["provisioned"]
        .as_bool()
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(json!({"ok":!apply || provisioned,"status":status,
        "receipt":state.join("provisioning-receipt.json")}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cli_status_uses_the_service_wire_contract_and_checks_the_reply_id() -> io::Result<()> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../support-service/tests/platform-status.json"
        ))?;
        for stale in [false, true] {
            let name = format!(r"\\.\pipe\rd-unit-platform-{}", rd_local_api::identifier()?);
            let mut server = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&name)?;
            let mut client = ClientOptions::new()
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(&name)?;
            let serve = async {
                server.connect().await?;
                let request = wire::read(&mut server).await?;
                assert!(request["id"].as_str().is_some_and(rd_local_api::uuid));
                let mut expected = fixture["request"].clone();
                expected["id"] = request["id"].clone();
                assert_eq!(request, expected);
                let mut reply = fixture["reply"].clone();
                if !stale {
                    reply["id"] = request["id"].clone();
                }
                wire::send(&mut server, &reply).await
            };
            let received = async { call(&mut client, "platform.status", json!({}), 75).await };
            let (sent, result) = timeout(Duration::from_secs(3), async {
                tokio::join!(serve, received)
            })
            .await?;
            sent?;
            if stale {
                assert!(result.is_err());
                continue;
            }
            let status = live_status(result)?;
            assert!(status["available"] == true && status["identityVerified"] == true);
            assert_eq!(status["serviceVersion"], "1.2.3.4");
            assert_eq!(status["firewallReady"], false);
        }
        Ok(())
    }

    #[test]
    fn identity_and_health_are_independent() -> io::Result<()> {
        let data = json!({"protocolVersion":2,"firewallReady":true,"interactiveInput":true});
        let incompatible = live_status(Ok(data))?;
        assert_eq!(incompatible["identityVerified"], true);
        assert_eq!(incompatible["available"], false);
        assert_eq!(incompatible["firewallReady"], false);
        assert_eq!(incompatible["interactiveInputAvailable"], false);
        let rejected = live_status(Err(io::ErrorKind::PermissionDenied.into()))?;
        assert_eq!(rejected["availability"], "IdentityRejected");
        assert_eq!(rejected["identityVerified"], false);
        for flag in [Value::Bool(false), Value::Null, json!("true")] {
            let denied = live_status(Ok(json!({"protocolVersion":1, "identityVerified":flag,
                "firewallReady":true, "interactiveInput":true})))?;
            assert_eq!(denied, rejected);
        }
        assert_eq!(
            live_status(Ok(json!({"protocolVersion":1})))?["available"],
            true
        );
        assert!(live_status(Err(io::ErrorKind::Interrupted.into())).is_err());
        Ok(())
    }
}
