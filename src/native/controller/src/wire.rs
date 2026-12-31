//! RD's length-prefixed JSON protocol. Keep ownership of a request and its
//! corresponding reply together. No automatic replay after a partial write.
use super::invalid;
use serde::Serialize;
use serde_json::Value;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

pub const MAX_FRAME: usize = 4 * 1024 * 1024;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request<'a> {
    pub id: String,
    token: &'a str,
    operation: &'a str,
    args: Value,
    timeout_seconds: i64,
    binary_sha256: &'a str,
    pub desktop_generation: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sign_in_desktop: bool,
}

impl<'a> Request<'a> {
    pub fn new(
        operation: &'a str,
        token: &'a str,
        binary: &'a str,
        args: Value,
        seconds: impl Into<i64>,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            token,
            operation,
            args,
            timeout_seconds: seconds.into(),
            binary_sha256: binary,
            desktop_generation: 0,
            sign_in_desktop: false,
        }
    }
}

pub async fn send(stream: &mut (impl AsyncWrite + Unpin), item: &impl Serialize) -> io::Result<()> {
    let bytes = Zeroizing::new(serde_json::to_vec(item)?);
    if bytes.is_empty() || bytes.len() > MAX_FRAME {
        return Err(invalid("Invalid frame length."));
    }
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

pub async fn bytes(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    let length = stream.read_u32().await? as usize;
    if !(1..=MAX_FRAME).contains(&length) {
        return Err(invalid("Invalid frame length."));
    }
    let mut buffer = vec![0; length];
    stream.read_exact(&mut buffer).await?;
    Ok(buffer)
}

pub async fn read(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Value> {
    let bytes = Zeroizing::new(bytes(stream).await?);
    Ok(serde_json::from_slice(&bytes)?)
}

pub async fn raw_reply(stream: &mut (impl AsyncRead + Unpin), id: &str) -> io::Result<Value> {
    let reply = read(stream).await?;
    if reply["id"].as_str() != Some(id) {
        return Err(invalid("Reply did not match the request."));
    }
    if !reply["ok"].is_boolean() {
        return Err(invalid("Invalid reply status."));
    }
    Ok(reply)
}

pub async fn reply(stream: &mut (impl AsyncRead + Unpin), id: &str) -> io::Result<Value> {
    require(raw_reply(stream, id).await?)
}

pub fn require(mut reply: Value) -> io::Result<Value> {
    if reply["ok"].as_bool() != Some(true) {
        return Err(remote_error(&reply));
    }
    if reply["data"]["shuttingDown"] == true || reply["data"]["error"] == "device_shutting_down" {
        return Err(shutdown());
    }
    Ok(reply["data"].take())
}

#[derive(Clone, Copy, Debug)]
struct RemoteFailure {
    code: &'static str,
    message: &'static str,
}

impl std::fmt::Display for RemoteFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for RemoteFailure {}

/// Heartbeat termination is observed separately by the UI and live streams.
/// Preserve the wire code for every observer, including shutdown notices.
pub(super) fn repeat_error(error: &io::Error) -> io::Error {
    if let Some(remote) = error
        .get_ref()
        .and_then(|e| e.downcast_ref::<RemoteFailure>())
    {
        io::Error::new(error.kind(), *remote)
    } else if let Some(os) = error.raw_os_error() {
        io::Error::from_raw_os_error(os)
    } else {
        io::Error::new(error.kind(), error.to_string())
    }
}

pub fn remote_error_code(error: &io::Error) -> Option<&str> {
    error
        .get_ref()?
        .downcast_ref::<RemoteFailure>()
        .map(|e| e.code)
}

pub fn shutdown() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        RemoteFailure {
            code: "device_shutting_down",
            message: "The remote device is shutting down.",
        },
    )
}

pub fn ended() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        RemoteFailure {
            code: "session_ended",
            message: "The remote support session ended.",
        },
    )
}

pub fn remote_error(reply: &Value) -> io::Error {
    use io::ErrorKind::*;
    let code = [
        "device_shutting_down",
        "session_ended",
        "desktop_ending",
        "session_changed",
        "session_busy",
        "consent_required",
        "support_disabled",
        "access_denied",
        "admin_rejected",
        "permission_denied",
        "input_blocked",
        "cancelled_or_timeout",
        "operation_failed",
        "transfer_failed",
        "stream_failed",
        "not_connected",
        "screen_unavailable",
        "invalid_request",
        "invalid_id",
        "unsupported",
        "binary_mismatch",
        "protected_update_required",
        "clipboard_unavailable",
        "target_changed",
    ]
    .into_iter()
    .find(|code| reply["error"] == *code)
    .unwrap_or("remote_failure");
    let (kind, message) = match code {
        "device_shutting_down" => return shutdown(),
        "session_ended" => return ended(),
        "session_changed" | "desktop_ending" => (Interrupted, "Windows changed desktops."),
        "session_busy" => (ResourceBusy, "The device is already in use."),
        "consent_required" => (
            PermissionDenied,
            "The active user has not approved screen sharing.",
        ),
        "support_disabled" => (
            PermissionDenied,
            "Receiving support is disabled on this device.",
        ),
        "access_denied" | "admin_rejected" | "permission_denied" => {
            (PermissionDenied, "Device or controller access denied.")
        }
        "input_blocked" => (
            PermissionDenied,
            "Windows is blocking input on this desktop.",
        ),
        "cancelled_or_timeout" => (TimedOut, "The operation was cancelled or timed out."),
        "operation_failed" => (Other, "The remote operation failed."),
        "transfer_failed" => (InvalidData, "The transfer was not verified."),
        "stream_failed" => (Other, "The remote screen stream failed."),
        "unsupported" => (
            Unsupported,
            "This operation is unavailable on the active receiver.",
        ),
        "binary_mismatch" => (InvalidData, "The signed Windows releases do not match."),
        "protected_update_required" => (Unsupported, "The receiving PC requires a local update."),
        _ => (Other, "The device did not confirm the requested operation."),
    };
    io::Error::new(kind, RemoteFailure { code, message })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn reject_unbounded_reads_and_crossed_replies() {
        let terminal = std::sync::OnceLock::from(shutdown());
        let notice = repeat_error(terminal.get().unwrap());
        assert_eq!(remote_error_code(&notice), Some("device_shutting_down"));
        assert_eq!(notice.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(
            remote_error_code(&repeat_error(&remote_error(
                &json!({"error":"session_ended"})
            ))),
            Some("session_ended")
        );
        assert!(bytes(&mut &b"\xff\xff\xff\xff"[..]).await.is_err());
        let mut frame = Vec::new();
        send(
            &mut frame,
            &json!({"id":"a","ok":true,"data":{"shuttingDown":true}}),
        )
        .await
        .unwrap();
        assert_eq!(
            reply(&mut frame.as_slice(), "b").await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            reply(&mut frame.as_slice(), "a").await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        frame.clear();
        let failure = json!({"id":"b","ok":false,"error":"permission_denied","message":"denied"});
        send(&mut frame, &failure).await.unwrap();
        assert_eq!(
            raw_reply(&mut frame.as_slice(), "b").await.unwrap(),
            failure
        );
        assert_eq!(
            reply(&mut frame.as_slice(), "b").await.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
