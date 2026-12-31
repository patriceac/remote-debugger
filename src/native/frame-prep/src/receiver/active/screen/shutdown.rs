//! A confirmed Windows shutdown wakes each authorized stream's own writer.
//! The UI never opens a connection, writes to a socket or waits for an ACK.
use rd_controller::wire;
use serde_json::json;
use std::{
    io,
    sync::{Condvar, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::Notify,
    time::timeout,
};

static VIEWERS: Mutex<usize> = Mutex::new(0);
static DRAINED: Condvar = Condvar::new();
static ENDING: Notify = Notify::const_new();

fn notify() {
    ENDING.notify_waiters();
    if let Ok(count) = VIEWERS.try_lock() {
        // One deadline for every stream combined. A stalled transport
        // cannot hold up Windows logout or the other viewers.
        drop(DRAINED.wait_timeout_while(count, Duration::from_millis(220), |n| *n != 0));
    }
}

pub(super) struct Viewer;

impl Viewer {
    pub(super) fn begin() -> Self {
        rd_desktop::on_windows_ending(notify);
        *VIEWERS.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Self
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        *VIEWERS.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        DRAINED.notify_all();
    }
}

pub(super) async fn ending() {
    // Subscribe before reading the latch to cover an already pending shutdown.
    let wake = ENDING.notified();
    if !rd_desktop::windows_ending() {
        wake.await;
    }
}

pub(super) async fn send(
    writer: &mut (impl AsyncWrite + Unpin),
    id: &str,
    binary: bool,
) -> io::Result<()> {
    let data = json!({"type":"session_ended","error":"device_shutting_down","shuttingDown":true});
    timeout(Duration::from_millis(180), async {
        if binary {
            let now = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
            writer
                .write_all(&crate::stream::control(&data, now as i64)?)
                .await?;
        } else {
            wire::send(writer, &json!({"id":id,"ok":true,"data":data})).await?;
        }
        writer.flush().await
    })
    .await
    .map_err(|_| io::ErrorKind::TimedOut)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn terminal_notice_follows_negotiation_and_never_needs_an_ack() -> io::Result<()> {
        let (mut viewer, mut writer) = tokio::io::duplex(512);
        send(&mut writer, "fixture", false).await?;
        let init = wire::read(&mut viewer).await?;
        assert_eq!(init["id"], "fixture");
        assert_eq!(init["data"]["shuttingDown"], true);
        assert_eq!(init["data"]["error"], "device_shutting_down");
        send(&mut writer, "fixture", true).await?;
        let size = viewer.read_u32().await? as usize;
        assert!((26..512).contains(&size));
        assert_eq!(viewer.read_u8().await?, 3);
        assert_eq!(viewer.read_i64().await?, -1);
        assert!(viewer.read_i64().await? > 0);
        assert_eq!(viewer.read_f64().await?, 0.0);
        let mut data = vec![0; size - 25];
        viewer.read_exact(&mut data).await?;
        let packet: serde_json::Value = serde_json::from_slice(&data)?;
        assert_eq!(packet["type"], "session_ended");
        assert_eq!(packet, init["data"]);
        let (_stalled, mut blocked) = tokio::io::duplex(1);
        assert_eq!(
            send(&mut blocked, "fixture", true)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        Ok(())
    }
}
