//! CLI media operations use the saved connection's grant, never a viewer lease.
use super::SavedClient;
use crate::{
    invalid,
    relay::expired,
    session::files::{TransferContext, path_check, transfer_key},
    transport::Channel,
    wire,
};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, absolute},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::watch,
    time::timeout,
};

struct SavedTransfer<'a> {
    client: &'a SavedClient,
    cancel: &'a AtomicBool,
    generation: i64,
}

impl<'a> SavedTransfer<'a> {
    fn new(client: &'a SavedClient, remote: &str, cancel: &'a AtomicBool) -> io::Result<Self> {
        path_check(remote, false)?;
        let transfer = Self {
            client,
            cancel,
            generation: client.desktop_generation(),
        };
        transfer.check()?;
        Ok(transfer)
    }
}

impl TransferContext for SavedTransfer<'_> {
    fn key(&self, remote: &str) -> String {
        transfer_key(self.client.fingerprint(), remote)
    }

    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Acquire)
            || self.generation != self.client.desktop_generation()
        {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.client.check_grant()
    }

    async fn open(&self) -> io::Result<Channel> {
        self.client.open().await
    }

    fn request(&self, op: &'static str, args: Value) -> io::Result<wire::Request<'_>> {
        let mut request = self.client.request(op, args, 300)?;
        request.desktop_generation = self.generation;
        Ok(request)
    }

    async fn invoke(&self, op: &'static str, args: Value, seconds: u32) -> io::Result<Value> {
        self.check()?;
        self.client.exchange(op, args, seconds).await
    }
}

impl SavedClient {
    // The Windows CLI always stored upload state in the user's default vault,
    // even for an explicit connection file or an isolated worker profile.
    pub fn upload(
        &self,
        local: &Path,
        remote: &str,
        cancel: &AtomicBool,
        default_root: &Path,
    ) -> io::Result<Value> {
        let transfer = SavedTransfer::new(self, remote, cancel)?;
        let (_, commit) = self.run(
            cancel,
            transfer.upload(&absolute(local)?, remote, true, &mut |_| {}, default_root),
        )?;
        Ok(commit)
    }

    pub fn download(&self, remote: &str, local: &Path, cancel: &AtomicBool) -> io::Result<Value> {
        let transfer = SavedTransfer::new(self, remote, cancel)?;
        let done = self.run(
            cancel,
            transfer.download(remote, &absolute(local)?, true, &mut |_| {}),
        )?;
        Ok(json!({"file":local, "size":done.size, "sha256":done.sha256}))
    }

    pub fn screenshot(&self, monitor: i32, cancel: &AtomicBool) -> io::Result<Value> {
        self.invoke("screenshot", json!({"monitor":monitor}), 60, cancel)
    }

    pub fn frames(
        self: &Arc<Self>,
        fps: u32,
        monitor: i32,
        seconds: u32,
    ) -> io::Result<SavedFrames> {
        let duration = seconds
            .checked_add(2)
            .ok_or_else(|| invalid("Invalid stream duration."))?;
        let (sender, latest) = watch::channel(Value::Null);
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let client = self.clone();
        let receiver = thread::Builder::new().spawn(move || {
            client.run(&cancel, async {
                let receive = async {
                    let mut stream = timeout(Duration::from_secs(30), client.open())
                        .await
                        .map_err(expired)??;
                    let request = client.request(
                        "screen.stream",
                        json!({"fps":fps,"monitor":monitor,"maxWidth":1920,"quality":65}),
                        duration,
                    )?;
                    wire::send(&mut stream, &request).await?;
                    receive_frames(&mut stream, &request.id, &sender).await
                };
                timeout(Duration::from_secs(seconds.into()), receive)
                    .await
                    .unwrap_or(Ok(()))
            })
        })?;
        Ok(SavedFrames {
            client: self.clone(),
            latest,
            stop,
            receiver: Some(receiver),
        })
    }
}

async fn receive_frames(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    id: &str,
    sender: &watch::Sender<Value>,
) -> io::Result<()> {
    loop {
        let frame = wire::reply(stream, id).await?;
        let sequence = frame["sequence"]
            .as_i64()
            .ok_or_else(|| invalid("Invalid frame sequence."))?;
        sender.send(frame).map_err(|_| io::ErrorKind::Interrupted)?;
        wire::send(stream, &json!({"sequence":sequence})).await?;
    }
}

/// Acknowledge receipt independently from presentation. A slow consumer sees
/// only the newest pending frame. Join the reader before the host DLL unloads.
pub struct SavedFrames {
    client: Arc<SavedClient>,
    latest: watch::Receiver<Value>,
    stop: Arc<AtomicBool>,
    receiver: Option<JoinHandle<io::Result<()>>>,
}

impl SavedFrames {
    pub fn next_frame(&mut self, cancel: &AtomicBool) -> io::Result<Value> {
        if self
            .client
            .run(cancel, async { Ok(self.latest.changed().await.is_ok()) })?
        {
            return Ok(self.latest.borrow_and_update().clone());
        }
        if let Some(reader) = self.receiver.take() {
            reader
                .join()
                .map_err(|_| io::Error::other("Stream receiver stopped."))??;
        }
        Ok(Value::Null)
    }
}

impl Drop for SavedFrames {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(reader) = self.receiver.take() {
            let _ = reader.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn receipt_precedes_presentation_and_wrong_request_never_replaces_frame() {
        let (mut viewer, mut peer) = tokio::io::duplex(512);
        let (tx, mut latest) = watch::channel(Value::Null);
        let send = async {
            for sequence in 0..3 {
                wire::send(
                    &mut peer,
                    &json!({"id":"req","ok":true,"data":{"sequence":sequence}}),
                )
                .await
                .unwrap();
                assert_eq!(
                    wire::read(&mut peer).await.unwrap(),
                    json!({"sequence":sequence})
                );
            }
            wire::send(
                &mut peer,
                &json!({"id":"other","ok":true,"data":{"sequence":3}}),
            )
            .await
            .unwrap();
        };
        let receive = async move { receive_frames(&mut viewer, "req", &tx).await };
        let (received, _) = tokio::join!(receive, send);
        assert_eq!(received.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(latest.borrow_and_update()["sequence"], 2);
        assert!(latest.changed().await.is_err());
    }
}
