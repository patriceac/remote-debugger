use super::{INVALID, Options, check, displays};
use crate::{
    capture::Size,
    dxgi::Capture,
    encoder::Codec,
    gdi::DesktopSurface,
    stream::sender::{Sample, Sender},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_controller::Geometry;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::oneshot;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

pub(super) struct Picture {
    pub(super) packet: Vec<u8>,
    pub(super) change: Option<Value>,
    pub(super) copy_ms: f64,
    pub(super) gpu: bool,
    captured: OffsetDateTime,
    geometry: Geometry,
    width: i32,
}

impl Picture {
    fn geometry(&self) -> Value {
        let g = &self.geometry;
        json!({"x":g.x,"y":g.y,"width":g.width,"height":g.height,"layoutId":g.layout_id})
    }

    pub(super) fn millis(&self) -> i64 {
        (self.captured.unix_timestamp_nanos() / 1_000_000) as i64
    }

    pub(super) fn start(&self, opts: Options) -> Value {
        json!({"type":"stream_started","codec":"jpeg","capture":"GDI","geometry":self.geometry(),
            "signedOut":false,"jpegRegions":opts.regions && self.geometry.width<=self.width,
            "streamIdle":opts.idle})
    }

    pub(super) fn jpeg(&self) -> io::Result<Value> {
        // Leave room for base64 expansion, geometry and the enclosing RPC.
        let frame = &self.packet;
        if frame.len() <= 29 || frame[4] != 1 {
            return Err(INVALID.into());
        }
        if frame.len() > 3 * 1024 * 1024 - 1024 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let seq = i64::from_be_bytes(frame[5..13].try_into().unwrap());
        let total = f64::from_be_bytes(frame[21..29].try_into().unwrap());
        let size = Size {
            width: self.geometry.width,
            height: self.geometry.height,
        }
        .target(self.width, false)?;
        Ok(
            json!({"sequence":seq,"capturedUtc":self.captured.format(&Rfc3339).map_err(|_|INVALID)?,
            "geometry":self.geometry(),"encodedWidth":size.width,"encodedHeight":size.height,
            "captureEncodeMs":total,"mime":"image/jpeg","data":STANDARD.encode(&frame[29..]),
            "copyMs":self.copy_ms,"jpegMs":(total-self.copy_ms).max(0.)}),
        )
    }
}

pub(super) struct Surface {
    opts: Options,
    geometry: Geometry,
    device: Vec<u16>,
    gdi: DesktopSurface,
    gpu: Option<Capture>,
    pixels: Vec<u8>,
    sender: Sender,
    previous: Option<[u8; 32]>,
    codec: Option<Codec>,
    announced: bool,
    prepared: bool,
}

impl Surface {
    pub(super) fn open(opts: Options) -> io::Result<Self> {
        let (geometry, device) = displays::display(opts.monitor)?;
        let area = i64::from(geometry.width) * i64::from(geometry.height);
        if !(1..=32 * 1024 * 1024).contains(&area) {
            return Err(INVALID.into());
        }
        let gdi =
            DesktopSurface::new(geometry.width, geometry.height).ok_or(io::ErrorKind::Other)?;
        Ok(Self {
            opts,
            geometry,
            device,
            gdi,
            gpu: None,
            pixels: Vec::new(),
            sender: Sender::default(),
            previous: None,
            codec: None,
            announced: false,
            prepared: false,
        })
    }

    fn prepare(&mut self, apartment: bool) -> io::Result<()> {
        self.prepared = true;
        let size = Size {
            width: self.geometry.width,
            height: self.geometry.height,
        };
        if apartment {
            self.gpu = Capture::for_monitor(&self.device, size.width, size.height);
            if self.gpu.is_some() {
                self.pixels
                    .resize((size.width * size.height * 4) as usize, 0);
            }
        }
        if self.opts.video {
            let target = size.target(self.opts.width, true)?;
            self.codec = Codec::new(size, target, self.opts.fps, self.opts.quality, true);
        }
        Ok(())
    }

    pub(super) fn capture(
        &mut self,
        sequence: i64,
        force: bool,
        interactive: bool,
        current: &impl Fn() -> bool,
    ) -> io::Result<Picture> {
        let g = &self.geometry;
        let size = Size {
            width: g.width,
            height: g.height,
        };
        check(current)?;
        if !displays::matches(&g.layout_id, None) {
            return Err(INVALID.into());
        }
        if force {
            self.previous = None;
            self.sender.reset();
        }
        let started = Instant::now();
        let mut picture = Picture {
            packet: Vec::new(),
            change: None,
            gpu: false,
            copy_ms: 0.,
            captured: OffsetDateTime::now_utc(),
            geometry: g.clone(),
            width: self.opts.width,
        };
        if let Some(gpu) = self.gpu.as_mut().filter(|_| !force) {
            match gpu.sample(&mut self.pixels) {
                Some(true) => picture.gpu = true,
                Some(false) => {
                    picture.gpu = true;
                    return Ok(picture);
                }
                None => {
                    self.gpu = None;
                    self.pixels = Vec::new();
                }
            }
        }
        let pixels = if picture.gpu {
            self.previous = None;
            &self.pixels[..]
        } else {
            self.gdi.pixels(g.x, g.y).ok_or(io::ErrorKind::Other)?
        };
        picture.copy_ms = started.elapsed().as_secs_f64() * 1000.;
        check(current)?;
        if !displays::matches(&g.layout_id, None) {
            return Err(INVALID.into());
        }
        if !picture.gpu && self.prepared {
            let fingerprint = Sha256::digest(pixels).into();
            if self.previous == Some(fingerprint) {
                return Ok(picture);
            }
            self.previous = Some(fingerprint);
        }
        let sample = Sample {
            pixels,
            size,
            layout: &g.layout_id,
            sequence,
            timestamp: picture.millis(),
            capture_ms: started.elapsed().as_secs_f64() * 1000.,
            max_width: self.opts.width,
            quality: self.opts.quality,
            fps: self.opts.fps,
            regions: self.opts.regions && (self.codec.is_none() || self.announced),
            gpu: picture.gpu,
            interactive,
        };
        let (packet, fallback) = self.sender.sample(sample, self.codec.as_mut())?;
        if fallback {
            self.codec = None;
            self.announced = false;
            picture.change = Some(
                json!({"type":"codec_changed","codec":"jpeg","reason":"Video encoding unavailable."}),
            );
        } else if packet.get(4) == Some(&2) && !self.announced {
            self.announced = true;
            picture.change = Some(json!({"type":"codec_changed","codec":"h264",
                "encoder":self.codec.as_ref().and_then(Codec::name)}));
        }
        picture.packet = packet;
        Ok(picture)
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

struct Command {
    sequence: i64,
    force: bool,
    interactive: bool,
    reply: oneshot::Sender<io::Result<Picture>>,
}

pub(super) struct Worker {
    commands: mpsc::SyncSender<Command>,
    stopped: Arc<AtomicBool>,
}

impl Worker {
    // All DIB, DXGI, WinRT and codec objects are created, used and destroyed
    // on one thread. Never queue another sample while the network is blocked.
    pub(super) fn start(
        opts: Options,
        grant: Arc<impl Fn() -> bool + Send + Sync + 'static>,
    ) -> io::Result<Self> {
        let (commands, queue) = mpsc::sync_channel::<Command>(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let cancel = stopped.clone();
        std::thread::Builder::new()
            .name("RD desktop capture".into())
            .spawn(move || {
                let current = || !cancel.load(Ordering::Acquire) && grant();
                let apartment = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
                    .ok()
                    .map(|_| Apartment);
                let mut surface = None;
                while let Ok(command) = queue.recv() {
                    let result = (|| {
                        check(&current)?;
                        if surface.is_none() {
                            surface = Some(Surface::open(opts)?);
                        }
                        let monitor = surface.as_mut().unwrap();
                        // The initial full JPEG is sent before either GPU capture
                        // or encoder initialization can delay the viewer.
                        if command.sequence > 0 && !monitor.prepared {
                            monitor.prepare(apartment.is_some())?;
                        }
                        let picture = monitor.capture(
                            command.sequence,
                            command.force,
                            command.interactive,
                            &current,
                        )?;
                        check(&current)?;
                        Ok(picture)
                    })();
                    let failed = result.is_err();
                    if command.reply.send(result).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(Self { commands, stopped })
    }

    pub(super) async fn next(
        &self,
        sequence: i64,
        force: bool,
        interactive: bool,
    ) -> io::Result<Picture> {
        let (reply, receiver) = oneshot::channel();
        self.commands
            .try_send(Command {
                sequence,
                force,
                interactive,
                reply,
            })
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        receiver.await.map_err(|_| io::ErrorKind::BrokenPipe)?
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_frame_uses_the_same_jpeg_for_binary_and_json() -> io::Result<()> {
        let mut sender = Sender::default();
        let pixels = vec![0x5a; 320 * 240 * 4];
        let (packet, fallback) = sender.sample(
            Sample {
                pixels: &pixels,
                size: Size {
                    width: 320,
                    height: 240,
                },
                layout: &"A".repeat(64),
                sequence: 7,
                timestamp: 123,
                capture_ms: 1.5,
                max_width: 320,
                quality: 65,
                fps: 30,
                regions: false,
                gpu: false,
                interactive: false,
            },
            None,
        )?;
        assert!(!fallback);
        let picture = Picture {
            packet,
            change: None,
            copy_ms: 1.,
            gpu: false,
            width: 320,
            captured: OffsetDateTime::from_unix_timestamp_nanos(123_000_000).unwrap(),
            geometry: Geometry {
                x: -320,
                y: 0,
                width: 320,
                height: 240,
                layout_id: "A".repeat(64),
            },
        };
        let json = picture.jpeg()?;
        assert_eq!(json["sequence"], 7);
        assert_eq!(json["geometry"]["x"], -320);
        assert_eq!(json["encodedWidth"], 320);
        assert_eq!(json["mime"], "image/jpeg");
        let body = STANDARD.decode(json["data"].as_str().unwrap()).unwrap();
        assert_eq!(&body, &picture.packet[29..]);
        let mut decoder = rd_video::Decoder::new(false, false)?;
        assert_eq!(
            decoder.decode(1, &body)?.unwrap().pixels().len(),
            320 * 240 * 4
        );
        Ok(())
    }
}
