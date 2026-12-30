//! Packet production only. The session owns transport, screen acquisition,
//! generation changes, consent and the timing of each new source sample.
use crate::{Frame, Pool, ffmpeg::Writer, gdi, invalid, size};
use std::{io, sync::Arc, time::Instant};

#[derive(Clone, Copy, Debug)]
pub struct EncodeSettings {
    pub fps: u32,
    pub max_width: u32,
    pub quality: u32,
    pub h264: bool,
    pub prefer_hardware: bool,
    pub jpeg_regions: bool,
    /// Only WGC and DXGI can mix JPEG regions into the H.264 stream.
    pub gpu_source: bool,
    /// Send 0, 1 or 2 initial JPEG frames before opening a cold video codec.
    pub preview_frames: u8,
}

impl Default for EncodeSettings {
    fn default() -> Self {
        Self {
            fps: 30,
            max_width: 1920,
            quality: 65,
            h264: true,
            prefer_hardware: true,
            jpeg_regions: false,
            gpu_source: false,
            preview_frames: 0,
        }
    }
}

/// The transport must communicate a changed codec or source geometry before
/// writing this packet. A type 4 JPEG region can belong to an H.264 stream.
#[derive(Debug)]
pub struct Encoded {
    pub sequence: i64,
    pub kind: u8,
    pub payload: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub codec: &'static str,
    pub encoder: Option<&'static str>,
    pub jpeg_regions: bool,
    pub fallback_reason: Option<String>,
    pub encode_ms: f64,
}

pub(super) fn dimensions(frame: &Frame, max_width: u32, h264: bool) -> (u32, u32) {
    let mut width = if max_width == 0 {
        frame.width
    } else {
        frame.width.min(max_width.clamp(320, 3840))
    };
    if h264 {
        width = (width & !1).max(2);
    }
    let mut height = (f64::from(frame.height) * f64::from(width) / f64::from(frame.width))
        .round_ties_even() as u32;
    if h264 {
        height = (height & !1).max(2);
    }
    (width, height.max(1))
}

enum Difference {
    Unchanged,
    Region([u32; 4]),
    Full,
}

fn difference(old: &Frame, current: &Frame, divisor: u32) -> Difference {
    let (w, h) = (current.width as usize, current.height as usize);
    let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
    let rows = current
        .pixels()
        .chunks_exact(w * 4)
        .zip(old.pixels().chunks_exact(w * 4));
    for (row, (a, b)) in rows.enumerate() {
        if a == b {
            continue;
        }
        let mut x = 0;
        while x < left && a[x * 4..x * 4 + 4] == b[x * 4..x * 4 + 4] {
            x += 1;
        }
        left = x;
        x = w;
        while x > right && a[x * 4 - 4..x * 4] == b[x * 4 - 4..x * 4] {
            x -= 1;
        }
        right = x;
        top = top.min(row);
        bottom = row + 1;
    }
    if bottom == 0 {
        return Difference::Unchanged;
    }
    let (x, y) = (left & !15, top & !15);
    let width = right.next_multiple_of(16).min(w) - x;
    let height = bottom.next_multiple_of(16).min(h) - y;
    if width * height <= w * h / divisor as usize {
        Difference::Region([x as u32, y as u32, width as u32, height as u32])
    } else {
        Difference::Full
    }
}

// Fast first repaint. Use the same single rounding step as CaptureBuffer.CopyHalf.
fn half(frame: &Frame) -> io::Result<Frame> {
    let mut out = Frame::allocate(frame.width / 2, frame.height / 2, &Pool::default())?;
    let stride = frame.width as usize * 4;
    for (rows, dst) in frame
        .pixels()
        .chunks_exact(2 * stride)
        .zip(out.unique_pixels().chunks_exact_mut(stride / 2))
    {
        let (top, bottom) = rows.split_at(stride);
        for ((a, b), pixel) in top
            .as_chunks::<8>()
            .0
            .iter()
            .zip(bottom.as_chunks::<8>().0)
            .zip(dst.as_chunks_mut::<4>().0)
        {
            for i in 0..3 {
                let sum = a[i] as u16 + a[i + 4] as u16 + b[i] as u16 + b[i + 4] as u16;
                pixel[i] = ((sum + 2) >> 2) as u8;
            }
            pixel[3] = 255;
        }
    }
    Ok(out)
}

/// The service already owns negotiation, JPEG patches and pacing. Reuse
/// the same H.264 implementation without running a second stream policy.
pub struct BitmapEncoder {
    frame: Frame,
    writer: Option<Writer>,
    settings: EncodeSettings,
    target: [u32; 2],
}

impl BitmapEncoder {
    pub fn new(source: [u32; 2], target: [u32; 2], settings: EncodeSettings) -> io::Result<Self> {
        if !(1..=60).contains(&settings.fps)
            || target.iter().any(|d| *d == 0 || !d.is_multiple_of(2))
        {
            return Err(invalid("Invalid H.264 dimensions or frame rate"));
        }
        let frame = Frame::allocate(source[0], source[1], &Pool::default())?;
        let writer = Writer::new(
            target,
            settings.fps,
            settings.quality,
            settings.prefer_hardware,
        )?;
        Ok(Self {
            frame,
            writer: Some(writer),
            settings,
            target,
        })
    }

    /// FFmpeg may require padding beyond the last visible scanline. A
    /// locked Windows bitmap does not promise that padding or a flat stride.
    pub fn pixels(&mut self) -> &mut [u8] {
        let len = self.frame.pixels().len();
        &mut self.frame.unique_pixels()[..len]
    }

    pub fn name(&self) -> Option<&'static str> {
        self.writer.as_ref().map(|w| w.name)
    }

    pub fn encode(&mut self, sequence: i64) -> io::Result<Vec<u8>> {
        video_packet(
            &mut self.writer,
            &self.frame,
            sequence,
            self.target,
            self.settings,
            &mut None,
        )
    }
}

fn video_packet(
    writer: &mut Option<Writer>,
    frame: &Frame,
    sequence: i64,
    target: [u32; 2],
    settings: EncodeSettings,
    reason: &mut Option<String>,
) -> io::Result<Vec<u8>> {
    let active = writer
        .as_mut()
        .ok_or_else(|| invalid("Closed H.264 encoder"))?;
    match active.encode(frame, sequence) {
        Err(error) if active.hardware_failed() => {
            *reason = Some(format!("{}: {error}", active.name));
            *writer = None;
            let mut software = Writer::new(target, settings.fps, settings.quality, false)?;
            let data = software.encode(frame, sequence)?;
            *writer = Some(software);
            Ok(data)
        }
        other => other,
    }
}

pub struct Encoder {
    settings: EncodeSettings,
    _runtime: Arc<gdi::Runtime>,
    source: Option<(u32, u32)>,
    preview: u8,
    writer: Option<Writer>,
    previous: Option<Frame>,
    last_sequence: Option<i64>,
    reason: Option<String>,
    slow: u8,
}

impl Encoder {
    pub fn new(mut settings: EncodeSettings) -> io::Result<Self> {
        settings.fps = settings.fps.clamp(1, 30);
        settings.quality = settings.quality.clamp(30, 95);
        settings.preview_frames = if settings.h264 {
            settings.preview_frames.min(2)
        } else {
            0
        };
        Ok(Self {
            settings,
            _runtime: gdi::Runtime::acquire()?,
            source: None,
            preview: settings.preview_frames,
            writer: None,
            previous: None,
            last_sequence: None,
            reason: None,
            slow: 0,
        })
    }

    /// Call on every generation, layout-ID or desktop change, even if the
    /// display dimensions stayed the same. No prior delta can cross this reset.
    pub fn reset(&mut self) {
        self.source = None;
        self.previous = None;
        self.writer = None;
        self.last_sequence = None;
        self.preview = self.settings.preview_frames;
        self.reason = None;
        self.slow = 0;
    }

    fn try_video(&mut self, frame: &Frame, sequence: i64, target: [u32; 2]) -> io::Result<Vec<u8>> {
        let started = Instant::now();
        let data = video_packet(
            &mut self.writer,
            frame,
            sequence,
            target,
            self.settings,
            &mut self.reason,
        )?;
        let budget = (750.0 / self.settings.fps as f64).max(50.0);
        if started.elapsed().as_secs_f64() * 1000.0 > budget {
            self.slow += 1;
        } else {
            self.slow = 0;
        }
        if self.slow >= 3 {
            return Err(io::Error::other(format!(
                "H.264 encode exceeded {budget:.0} ms for 3 frames"
            )));
        }
        Ok(data)
    }

    /// Every returned packet must be sent in sequence. An unchanged repaint
    /// returns None and does not advance the sequence. A skipped packet, new
    /// source size or reset always starts from a full picture.
    pub fn encode(
        &mut self,
        frame: &Frame,
        sequence: i64,
        interactive: bool,
    ) -> io::Result<Option<Encoded>> {
        if sequence < 0 || size(frame.width, frame.height)? != frame.pixels().len() {
            return Err(invalid("Invalid video source or sequence"));
        }
        let source = (frame.width, frame.height);
        if self.source != Some(source)
            || self
                .last_sequence
                .is_some_and(|s| s.checked_add(1) != Some(sequence))
        {
            self.reset();
            self.source = Some(source);
        }
        let settings = self.settings;
        let (vw, vh) = dimensions(frame, settings.max_width, true);
        let video = [vw, vh];
        if settings.h264 && self.preview == 0 && self.writer.is_none() && self.reason.is_none() {
            match Writer::new(
                video,
                settings.fps,
                settings.quality,
                settings.prefer_hardware,
            ) {
                Ok(writer) => self.writer = Some(writer),
                Err(error) => self.reason = Some(format!("x264 unavailable: {error}")),
            }
        }
        let full = dimensions(frame, settings.max_width, false);
        let patches = settings.jpeg_regions
            && source == full
            && (!settings.h264 || source == (vw, vh))
            && (self.writer.is_none() || settings.gpu_source);
        let started = Instant::now();
        let mut packet = None;
        if patches && let Some(old) = &self.previous {
            let divisor = if self.writer.is_none() {
                2
            } else if interactive {
                4
            } else {
                64
            };
            match difference(old, frame, divisor) {
                Difference::Unchanged => return Ok(None),
                Difference::Region(region @ [x, y, w, h]) => {
                    let quality = if self.writer.is_some() {
                        90
                    } else {
                        settings.quality
                    };
                    let jpeg = gdi::encode(frame, Some(region), w, h, quality)?;
                    if self.writer.is_none() || jpeg.len() <= 48 * 1024 {
                        let mut payload = Vec::with_capacity(jpeg.len() + 4);
                        payload.extend_from_slice(&(x as u16).to_be_bytes());
                        payload.extend_from_slice(&(y as u16).to_be_bytes());
                        payload.extend_from_slice(&jpeg);
                        packet = Some((4, payload, source));
                    }
                }
                Difference::Full => {}
            }
        }
        if packet.is_none() && self.writer.is_some() {
            match self.try_video(frame, sequence, video) {
                Ok(bytes) => packet = Some((2, bytes, (vw, vh))),
                Err(error) => {
                    self.writer = None;
                    self.reason = Some(format!("H.264 encode failed: {error}"));
                    self.slow = 0;
                }
            }
        }
        let (kind, payload, (width, height)) = if let Some(packet) = packet {
            packet
        } else if self.preview > 0
            && self.last_sequence.is_none()
            && frame.width >= 1600
            && frame.width % 2 == 0
            && frame.height % 2 == 0
            && frame.width / 2 <= full.0
        {
            let small = half(frame)?;
            (
                1,
                gdi::encode(&small, None, small.width, small.height, settings.quality)?,
                (small.width, small.height),
            )
        } else {
            (
                1,
                gdi::encode(frame, None, full.0, full.1, settings.quality)?,
                full,
            )
        };
        self.previous = (patches && self.preview == 0).then(|| frame.clone());
        self.preview = self.preview.saturating_sub(1);
        self.last_sequence = Some(sequence);
        Ok(Some(Encoded {
            sequence,
            kind,
            payload,
            width,
            height,
            codec: if self.writer.is_some() {
                "h264"
            } else {
                "jpeg"
            },
            encoder: self.writer.as_ref().map(|w| w.name),
            jpeg_regions: patches,
            fallback_reason: self.reason.clone(),
            encode_ms: started.elapsed().as_secs_f64() * 1000.0,
        }))
    }
}
