//! Authorized file requests for one interactive desktop grant. Reservations use
//! anonymous temporary files. Neither partial content nor IDs survive the grant.
mod paths;
#[cfg(test)]
mod tests;
mod transfer;
mod tree;

use super::protocol::{failed, reply};
use paths::Locations;
use rd_controller::wire;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io, path::Path, sync::Mutex, time::Duration};
use tokio::io::{AsyncRead, AsyncWrite};

type Current<'a> = &'a (dyn Fn() -> bool + Send + Sync);
const INVALID: io::ErrorKind = io::ErrorKind::InvalidInput;
const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;

/// Share the same path and link checks with read-only update progress.
pub(super) fn open_readonly(path: &Path, contents: bool) -> io::Result<std::fs::File> {
    paths::open(path, contents)
}

fn check(current: Current<'_>) -> io::Result<()> {
    current()
        .then_some(())
        .ok_or_else(|| io::ErrorKind::Interrupted.into())
}

fn text<'a>(args: &'a Value, name: &str) -> io::Result<&'a str> {
    args[name].as_str().ok_or_else(|| INVALID.into())
}

pub(super) struct Files {
    locations: Locations,
    uploads: transfer::Uploads,
    receipts: Mutex<HashMap<String, Receipt>>,
}

struct Receipt {
    signature: [u8; 32],
    reply: Option<Value>,
}

impl Files {
    pub(super) fn new(root: &Path) -> io::Result<Self> {
        crate::user_context::standard_sid().ok_or(DENIED)?;
        Ok(Self {
            locations: Locations::new(root)?,
            uploads: Default::default(),
            receipts: Default::default(),
        })
    }

    // The last acknowledgement can disappear after a successful rename.
    // A retry gets the original outcome and cannot consume a new reservation.
    fn reserve_reply(&self, id: &str, op: &str, args: &Value) -> io::Result<Option<Value>> {
        let signature = Sha256::digest(serde_json::to_vec(&(op, args))?).into();
        let mut receipts = self.receipts.lock().map_err(|_| DENIED)?;
        if let Some(saved) = receipts.get(id) {
            return Ok(Some(
                if saved.signature == signature
                    && let Some(reply) = &saved.reply
                {
                    reply.clone()
                } else {
                    failed(id, "id_conflict", "The request id is already in use.")
                },
            ));
        }
        if receipts.len() >= 2048 {
            return Ok(Some(failed(
                id,
                "session_limit",
                "The upload receipt limit was reached.",
            )));
        }
        receipts.insert(
            id.into(),
            Receipt {
                signature,
                reply: None,
            },
        );
        Ok(None)
    }

    pub(super) async fn handle<S: AsyncRead + AsyncWrite + Unpin + Send>(
        &self,
        socket: &mut S,
        request: &Value,
        current: impl Fn() -> bool + Send + Sync,
    ) -> io::Result<Value> {
        check(&current)?;
        let op = text(request, "operation")?;
        let id = text(request, "id")?;
        let args = &request["args"];
        if crate::receiver::operation::classify(op) != crate::receiver::operation::Handler::Files
            || !args.is_object()
            || id.len() > 128
        {
            return Err(INVALID.into());
        }
        // Continue checking a stalled peer even when neither half of a stream
        // is ready. Do not send a JSON error inside a raw byte stream.
        let revoked = async {
            while current() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(io::ErrorKind::Interrupted.into())
        };
        let run = async {
            let mut raw = false;
            let remember = matches!(op, "upload.commit" | "upload.abort");
            let response = if remember && let Some(previous) = self.reserve_reply(id, op, args)? {
                previous
            } else {
                let result = if op.starts_with("files") || op.starts_with("shell.") {
                    self.locations.tree(op, args, &current).await
                } else {
                    let mut stream = transfer::Stream {
                        socket,
                        id,
                        raw: &mut raw,
                        current: &current,
                    };
                    self.transfer(op, args, &mut stream).await
                };
                let response = match result {
                    Ok(data) => reply(id, data),
                    Err(e) if raw => return Err(e),
                    Err(_) => failed(
                        id,
                        "operation_failed",
                        "The requested file operation failed.",
                    ),
                };
                if remember {
                    self.receipts
                        .lock()
                        .map_err(|_| DENIED)?
                        .get_mut(id)
                        .ok_or(INVALID)?
                        .reply = Some(response.clone());
                }
                response
            };
            check(&current)?;
            let mut stream = transfer::Stream {
                socket,
                id,
                raw: &mut raw,
                current: &current,
            };
            tokio::time::timeout(Duration::from_secs(10), wire::send(&mut stream, &response))
                .await
                .map_err(|_| io::ErrorKind::TimedOut)??;
            Ok(response)
        };
        tokio::select! {biased; r=revoked=>r,r=run=>r}
    }
}
