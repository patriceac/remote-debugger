//! Same 256 KiB chunks, eight 2 MiB windows in flight and cumulative
//! length-prefixed integer acknowledgements as RemoteDebugger.Core.BulkTransfer.
use super::{TransferProgress, invalid};
use crate::{relay::expired, wire};
use std::{io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Semaphore, mpsc},
    time::timeout,
};
use zeroize::Zeroizing;

pub(super) const CHUNK: usize = 256 * 1024;
const WINDOW: u64 = 8 * CHUNK as u64;
const FLIGHT: usize = 8;
pub(super) const LIMIT: u64 = 16 * 1024 * 1024 * 1024;
pub(super) const IDLE: Duration = Duration::from_secs(300);

pub(super) fn check(offset: u64, total: u64) -> io::Result<()> {
    if offset > total || total > LIMIT {
        return Err(invalid("Invalid transfer size or offset."));
    }
    Ok(())
}

async fn copy_window(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    offset: u64,
    total: u64,
    buf: &mut [u8],
) -> io::Result<u64> {
    let end = total.min(offset + WINDOW);
    let mut at = offset;
    while at < end {
        let n = (end - at).min(buf.len() as u64) as usize;
        from.read_exact(&mut buf[..n]).await?;
        to.write_all(&buf[..n]).await?;
        at += n as u64;
    }
    to.flush().await?;
    Ok(end)
}

pub(super) async fn send(
    source: &mut (impl AsyncRead + Unpin),
    channel: &mut (impl AsyncRead + AsyncWrite + Unpin),
    offset: u64,
    total: u64,
    progress: &mut impl FnMut(TransferProgress),
) -> io::Result<()> {
    check(offset, total)?;
    progress(TransferProgress {
        transferred: offset,
        total,
    });
    let (mut reader, mut writer) = tokio::io::split(channel);
    let available = Semaphore::new(FLIGHT);
    let (tx, mut rx) = mpsc::channel(FLIGHT);
    let writer = async {
        let mut buf = Zeroizing::new(vec![0; CHUNK]);
        let mut at = offset;
        while at < total {
            let permit = available.acquire().await.map_err(io::Error::other)?;
            at = timeout(IDLE, copy_window(source, &mut writer, at, total, &mut buf))
                .await
                .map_err(expired)??;
            tx.send((at, permit))
                .await
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
        }
        drop(tx);
        Ok::<(), io::Error>(())
    };
    let acknowledgements = async {
        while let Some((expected, permit)) = rx.recv().await {
            let ack = timeout(IDLE, wire::read(&mut reader))
                .await
                .map_err(expired)??;
            if ack.as_u64() != Some(expected) {
                return Err(invalid("Incorrect transfer acknowledgement."));
            }
            progress(TransferProgress {
                transferred: expected,
                total,
            });
            drop(permit);
        }
        Ok(())
    };
    tokio::try_join!(writer, acknowledgements)?;
    Ok(())
}

pub(super) async fn receive(
    channel: &mut (impl AsyncRead + AsyncWrite + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    mut offset: u64,
    total: u64,
    progress: &mut impl FnMut(TransferProgress),
) -> io::Result<()> {
    check(offset, total)?;
    progress(TransferProgress {
        transferred: offset,
        total,
    });
    let mut buf = Zeroizing::new(vec![0; CHUNK]);
    while offset < total {
        offset = timeout(IDLE, copy_window(channel, output, offset, total, &mut buf))
            .await
            .map_err(expired)??;
        timeout(IDLE, wire::send(channel, &offset))
            .await
            .map_err(expired)??;
        progress(TransferProgress {
            transferred: offset,
            total,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn resume_exact_bytes_and_require_each_window_ack() {
        let (mut a, mut b) = tokio::io::duplex(8192);
        let source = vec![43; WINDOW as usize + 17];
        let mut input = &source[..];
        let mut output = Vec::new();
        let size = 7 + source.len() as u64;
        let mut sent = Vec::new();
        let mut received = Vec::new();
        let mut on_send = |p: TransferProgress| sent.push(p.transferred);
        let mut on_receive = |p: TransferProgress| received.push(p.transferred);
        tokio::try_join!(
            send(&mut input, &mut a, 7, size, &mut on_send),
            receive(&mut b, &mut output, 7, size, &mut on_receive)
        )
        .unwrap();
        assert_eq!(sent, [7, 7 + WINDOW, size]);
        assert_eq!(sent, received);
        assert_eq!(output, source);
        assert!(check(7, 6).is_err() && check(0, LIMIT + 1).is_err());
    }
    #[tokio::test]
    async fn incorrect_ack_is_not_progress() {
        let (mut a, mut b) = tokio::io::duplex(32);
        wire::send(&mut b, &2u64).await.unwrap();
        let mut last = 0;
        assert!(
            send(&mut &b"abc"[..], &mut a, 0, 3, &mut |p| last =
                p.transferred)
            .await
            .is_err()
        );
        assert_eq!(last, 0);
    }
}
