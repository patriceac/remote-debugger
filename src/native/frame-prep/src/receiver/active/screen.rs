//! The unlocked user process owns its capture surfaces. There is no capture
//! handoff to a privileged desktop. Closing the grant cancels both transport
//! directions and prevents the worker from starting another capture.
mod control;
mod sample;
mod shutdown;

use super::{DENIED, INVALID, limited};
use crate::{
    monitors as displays,
    stream::{self, Schedule, Window},
};
pub(super) use control::{input, input_scope};
use rd_controller::wire;
use serde_json::{Value, json};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Notify, mpsc},
    time::{sleep, timeout},
};

static REFRESH: AtomicU64 = AtomicU64::new(0);
static INPUT: AtomicU64 = AtomicU64::new(0);
static WAKE: Notify = Notify::const_new();

fn input_activity() {
    INPUT.fetch_add(1, Ordering::Release);
    WAKE.notify_waiters();
}

pub(super) fn refresh() {
    REFRESH.fetch_add(1, Ordering::Release);
    WAKE.notify_waiters();
}

fn check(current: &impl Fn() -> bool) -> io::Result<()> {
    if !current() || !rd_local_api::trial::active_user() {
        return Err(DENIED.into());
    }
    Ok(())
}

pub(super) fn monitors(current: impl Fn() -> bool) -> io::Result<Value> {
    check(&current)?;
    let result = displays::list()?;
    check(&current)?;
    Ok(result)
}

pub(super) fn screenshot(args: &Value, current: impl Fn() -> bool) -> io::Result<Value> {
    let opts = Options::parse(args, true)?;
    check(&current)?;
    let mut surface = sample::Surface::open(opts)?;
    let picture = surface.capture(0, false, false, &current)?;
    let reply = picture.jpeg()?;
    check(&current)?;
    Ok(reply)
}

#[derive(Clone, Copy)]
struct Options {
    monitor: i32,
    width: i32,
    quality: i32,
    fps: i32,
    binary: bool,
    idle: bool,
    video: bool,
    regions: bool,
    interactive: bool,
}

fn number(args: &Value, key: &str, default: i32) -> io::Result<i32> {
    match args.get(key) {
        None => Ok(default),
        Some(n) => n
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| INVALID.into()),
    }
}

impl Options {
    fn parse(args: &Value, single: bool) -> io::Result<Self> {
        if !args.is_object()
            || [
                "signInDesktop",
                "signedOut",
                "viewerLogon",
                "allowPrivileged",
            ]
            .iter()
            .any(|k| args.get(k).is_some_and(|v| v != false))
        {
            return Err(INVALID.into());
        }
        let monitor = number(args, "monitor", 0)?;
        if monitor < -1 {
            return Err(INVALID.into());
        }
        let width = match number(args, "maxWidth", if single { 0 } else { 1920 })? {
            0 if single => 0,
            n if n > 0 => n.clamp(320, 3840),
            _ => return Err(INVALID.into()),
        };
        let quality = number(args, "quality", if single { 85 } else { 65 })?.clamp(30, 95);
        let fps = number(args, "fps", 15)?.clamp(1, 30);
        let binary = !single && args["codec"] == "auto";
        if !single && args.get("codec").is_some() && !binary {
            return Err(INVALID.into());
        }
        let video = binary && args["h264"] == true;
        let mobile = args["mobileController"] == true;
        let idle = binary && !mobile && args["streamIdle"] == true;
        let interactive = idle && fps == 30 && number(args, "interactiveFps", 0)? == 60;
        let regions = binary
            && args["jpegRegions"] == true
            && (interactive || mobile && !video && width == 1280);
        Ok(Self {
            monitor,
            width,
            quality,
            fps,
            binary,
            video,
            idle,
            regions,
            interactive,
        })
    }
}

// Read independently from the producer so a disconnected viewer is noticed
// even while the desktop is idle. Acknowledgements never carry another RPC.
async fn acknowledgements(
    mut reader: impl AsyncRead + Unpin,
    sender: mpsc::Sender<i64>,
) -> io::Result<()> {
    let mut buffer = [0; 128];
    loop {
        let n = reader.read_u32().await? as usize;
        if !(1..=buffer.len()).contains(&n) {
            return Err(INVALID.into());
        }
        reader.read_exact(&mut buffer[..n]).await?;
        let reply: Value = serde_json::from_slice(&buffer[..n])?;
        let seq = reply["sequence"]
            .as_i64()
            .filter(|s| *s >= -1)
            .ok_or(INVALID)?;
        sender.try_send(seq).map_err(|_| INVALID)?;
    }
}

struct Pending {
    window: Window,
    received: mpsc::Receiver<i64>,
    limit: i32,
}

impl Pending {
    fn confirm(&mut self, seq: i64) -> io::Result<()> {
        if stream::ack(&mut self.window, 0, seq, 0, 0) != 1 {
            return Err(INVALID.into());
        }
        Ok(())
    }

    async fn wait(&mut self) -> io::Result<()> {
        let seq = timeout(Duration::from_secs(5), self.received.recv())
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
            .ok_or(io::ErrorKind::BrokenPipe)?;
        self.confirm(seq)
    }

    async fn sent(&mut self, seq: i64) -> io::Result<()> {
        match stream::ack(&mut self.window, self.limit, seq, 0, 0) {
            0 => Ok(()),
            1 => self.wait().await,
            _ => Err(INVALID.into()),
        }
    }

    async fn observe(&mut self, idle: bool) -> io::Result<()> {
        while let Ok(seq) = self.received.try_recv() {
            self.confirm(seq)?;
        }
        if idle {
            while self.window.pending() {
                self.wait().await?;
            }
        }
        Ok(())
    }
}

async fn send_packet(writer: &mut (impl AsyncWrite + Unpin), packet: &[u8]) -> io::Result<()> {
    limited(
        timeout(Duration::from_secs(5), async {
            writer.write_all(packet).await?;
            writer.flush().await
        })
        .await,
    )
}

async fn send_frames(
    mut writer: impl AsyncWrite + Unpin,
    id: &str,
    opts: Options,
    mut pending: Pending,
    current: Arc<impl Fn() -> bool + Send + Sync + 'static>,
) -> io::Result<()> {
    let _viewer = shutdown::Viewer::begin();
    let mut negotiated = false;
    if rd_desktop::windows_ending() {
        return shutdown::send(&mut writer, id, false).await;
    }
    let worker = sample::Worker::start(opts, current.clone())?;
    // Interrupt only capture and ACK waits. Cancelling an in-flight packet
    // here could leave a partial image in front of the terminal control.
    macro_rules! wait {
        ($work:expr) => {
            tokio::select! {
                biased;
                _ = shutdown::ending() => return shutdown::send(&mut writer, id, negotiated).await,
                result = $work => result?,
            }
        };
    }
    let clock = Instant::now();
    let mut state = Schedule::default();
    let mut input = INPUT.load(Ordering::Acquire);
    let mut epoch = REFRESH.load(Ordering::Acquire);
    let mut sequence = 0;
    let mut last_sent = clock;
    let mut interactive_until = clock;
    stream::wait(&mut state, 0, opts.fps, 0, 0, 0., 0.);
    loop {
        wait!(pending.observe(false));
        let started = Instant::now();
        let wake = WAKE.notified();
        let next = REFRESH.load(Ordering::Acquire);
        let force = next != epoch;
        epoch = next;
        let activity = INPUT.load(Ordering::Acquire);
        let active = activity != input || force;
        input = activity;
        if active {
            interactive_until = started + Duration::from_millis(150);
        }
        let picture = wait!(worker.next(sequence, force, started < interactive_until));
        check(&*current)?;
        let changed = !picture.packet.is_empty();
        if changed {
            if opts.binary {
                if sequence == 0 {
                    let negotiation = json!({"id":id,"ok":true,"data":picture.start(opts)});
                    limited(
                        timeout(
                            Duration::from_secs(5),
                            wire::send(&mut writer, &negotiation),
                        )
                        .await,
                    )?;
                    negotiated = true;
                    if rd_desktop::windows_ending() {
                        return shutdown::send(&mut writer, id, true).await;
                    }
                }
                if let Some(change) = &picture.change {
                    let notice = stream::control(change, picture.millis())?;
                    send_packet(&mut writer, &notice).await?;
                    wait!(pending.sent(-1));
                }
                check(&*current)?;
                send_packet(&mut writer, &picture.packet).await?;
            } else {
                let frame = json!({"id":id,"ok":true,"data":picture.jpeg()?});
                check(&*current)?;
                limited(timeout(Duration::from_secs(5), wire::send(&mut writer, &frame)).await)?;
            }
            wait!(pending.sent(sequence));
            sequence += 1;
            last_sent = Instant::now();
        } else {
            wait!(pending.observe(true));
            if opts.idle && last_sent.elapsed() >= Duration::from_secs(2) {
                check(&*current)?;
                let packet = stream::control(&json!({"type":"stream_idle"}), picture.millis())?;
                send_packet(&mut writer, &packet).await?;
                wait!(pending.sent(-1));
                last_sent = Instant::now();
            }
        }
        let now = clock.elapsed().as_millis() as i64;
        let work = started.elapsed().as_secs_f64() * 1000.;
        let flags = u32::from(picture.gpu)
            | (u32::from(opts.interactive) << 1)
            | (u32::from(opts.regions) << 2)
            | 8;
        if active {
            stream::wait(&mut state, 1, opts.fps, flags, now, work, picture.copy_ms);
        }
        let wait = stream::wait(
            &mut state,
            if changed { 2 } else { 3 },
            opts.fps,
            flags,
            now,
            work,
            picture.copy_ms,
        );
        if wait.ms > 0. {
            tokio::select! {
                _=sleep(Duration::from_secs_f64(wait.ms/1000.))=>{},
                _=wake=>{},
                _=shutdown::ending()=>{},
            }
        }
    }
}

pub(super) async fn stream<S: AsyncRead + AsyncWrite + Unpin + Send>(
    socket: &mut S,
    request: &Value,
    current: impl Fn() -> bool + Send + Sync + 'static,
) -> io::Result<()> {
    let opts = Options::parse(&request["args"], false)?;
    let id = request["id"].as_str().ok_or(INVALID)?;
    check(&current)?;
    let current = Arc::new(current);
    let (reader, writer) = tokio::io::split(socket);
    let (sender, received) = mpsc::channel(4);
    let pending = Pending {
        window: Window::default(),
        received,
        limit: if opts.interactive { 4 } else { 2 },
    };
    tokio::select! {
        result=acknowledgements(reader,sender)=>result,
        result=send_frames(writer,id,opts,pending,current.clone())=>result,
        result=async {loop{sleep(Duration::from_millis(50)).await;check(&*current)?;}}=>result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn revoked_grant_never_opens_a_surface_or_writes_a_reply() {
        let (mut client, mut receiver) = tokio::io::duplex(128);
        let request = json!({"id":"example","args":{"codec":"auto","fps":30}});
        let error = stream(&mut receiver, &request, || false).await.unwrap_err();
        assert_eq!(error.kind(), DENIED);
        drop(receiver);
        assert!(client.read_u8().await.is_err());
        assert_eq!(screenshot(&json!({}), || false).unwrap_err().kind(), DENIED);
        assert_eq!(monitors(|| false).unwrap_err().kind(), DENIED);
    }

    #[tokio::test]
    async fn control_ack_is_ordered_and_oversized_replies_are_rejected() -> io::Result<()> {
        let (mut client, receiver) = tokio::io::duplex(512);
        let (sender, received) = mpsc::channel(4);
        let task = tokio::spawn(acknowledgements(receiver, sender));
        let mut pending = Pending {
            window: Window::default(),
            received,
            limit: 2,
        };
        pending.sent(0).await?;
        wire::send(&mut client, &json!({"sequence":0})).await?;
        pending.sent(-1).await?;
        assert!(pending.confirm(0).is_err());
        pending.confirm(-1)?;
        client.write_u32(129).await?;
        assert_eq!(task.await.unwrap().unwrap_err().kind(), INVALID);
        Ok(())
    }

    #[test]
    fn only_negotiated_modes_and_normal_user_desktops() {
        let auto = Options::parse(
            &json!({"codec":"auto","monitor":-1,"streamIdle":true,
            "fps":30,"interactiveFps":60,"jpegRegions":true,"h264":true}),
            false,
        )
        .unwrap();
        assert!(auto.binary && auto.interactive && auto.video && auto.idle && auto.regions);
        let cli = Options::parse(&json!({"fps":5,"quality":65}), false).unwrap();
        assert!(!cli.binary && !cli.video && !cli.regions);
        for bad in [
            json!({"monitor":-2}),
            json!({"signInDesktop":true}),
            json!({"codec":"unknown"}),
            json!({"monitor":4_294_967_296u64}),
        ] {
            assert!(Options::parse(&bad, false).is_err());
        }
    }
}
