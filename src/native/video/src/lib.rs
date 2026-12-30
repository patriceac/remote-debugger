//! Native Windows viewer. The transport validates desktop generations and
//! acknowledgements, then feeds packets in wire order, including delta frames.
//! Deliver only the latest decoded Frame to the presentation thread.

mod encode;
mod ffmpeg;
mod gdi;
mod present;

use std::{
    io,
    sync::{Arc, Mutex, Weak},
};

pub use encode::{BitmapEncoder, EncodeSettings, Encoded, Encoder};
pub use gdi::encode_bitmap_jpeg;
pub use present::{Cursor, CursorPosition, paint};

const MAX_PACKET: usize = 4 * 1024 * 1024 - 25;
const MAX_PIXELS: u32 = 4096 * 4096;
const PADDING: usize = 64;

/// Check the JPEG header against the viewer bounds without allocating pixels.
pub fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let (w, h) = gdi::dimensions(bytes)?;
    size(w, h).ok()?;
    (bytes.len() <= 2 * 1024 * 1024 && bytes.ends_with(&[0xff, 0xd9])).then_some((w, h))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn size(width: u32, height: u32) -> io::Result<usize> {
    if !(1..=16_384).contains(&width)
        || !(1..=16_384).contains(&height)
        || width * height > MAX_PIXELS
    {
        return Err(invalid("Invalid or oversized desktop frame"));
    }
    Ok((width * height * 4) as usize)
}

// Keep one spare surface. The UI can still be painting an older frame while
// the decoder reconstructs the next one. No pool survives its stream.
type Pool = Arc<Mutex<Vec<u8>>>;

struct Surface {
    data: Vec<u8>,
    pool: Weak<Mutex<Vec<u8>>>,
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.upgrade()
            && let Ok(mut spare) = pool.lock()
            && spare.is_empty()
        {
            *spare = std::mem::take(&mut self.data);
        }
    }
}

/// Opaque, top-down BGRA with a stride of width * 4. Cloning shares pixels.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    surface: Arc<Surface>,
}

impl Frame {
    /// Take an opaque, tightly packed top-down Windows surface. The source's
    /// unused X byte can be zero, so normalize it before GDI+ composition.
    pub fn from_bgra(width: u32, height: u32, mut data: Vec<u8>) -> io::Result<Self> {
        let len = size(width, height)?;
        if data.len() != len {
            return Err(invalid("Invalid BGRA surface length"));
        }
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        data.reserve_exact(PADDING);
        data.resize(len + PADDING, 0);
        Ok(Self {
            width,
            height,
            surface: Arc::new(Surface {
                data,
                pool: Weak::new(),
            }),
        })
    }

    /// A sparse progress indicator can be as little as a single bright pixel.
    pub fn has_visible_pixels(&self) -> bool {
        self.pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 16 || p[1] > 16 || p[2] > 16)
    }

    /// Encode a standalone JPEG (for example, an existing local viewer frame).
    pub fn jpeg(&self, max_width: u32, quality: u32) -> io::Result<Vec<u8>> {
        let _runtime = gdi::Runtime::acquire()?;
        let (w, h) = encode::dimensions(self, max_width, false);
        gdi::encode(self, None, w, h, quality)
    }

    /// Scale both portrait and landscape images using a longest-edge limit.
    pub fn jpeg_bounded(&self, max_edge: u32, quality: u32) -> io::Result<(u32, u32, Vec<u8>)> {
        let _runtime = gdi::Runtime::acquire()?;
        let scale = (f64::from(max_edge.max(1)) / f64::from(self.width.max(self.height))).min(1.0);
        let dim = |n: u32| (f64::from(n) * scale).round_ties_even().max(1.0) as u32;
        let (w, h) = (dim(self.width), dim(self.height));
        Ok((w, h, gdi::encode(self, None, w, h, quality)?))
    }

    fn allocate(width: u32, height: u32, pool: &Pool) -> io::Result<Self> {
        let len = size(width, height)? + PADDING;
        let mut data = std::mem::take(&mut *pool.lock().unwrap());
        if data.capacity() > 2 * len {
            data = Vec::new();
        }
        data.resize(len, 0);
        let surface = Arc::new(Surface {
            data,
            pool: Arc::downgrade(pool),
        });
        Ok(Self {
            width,
            height,
            surface,
        })
    }

    pub fn pixels(&self) -> &[u8] {
        let bytes = &self.surface.data;
        &bytes[..bytes.len() - PADDING]
    }

    fn unique_pixels(&mut self) -> &mut [u8] {
        &mut Arc::get_mut(&mut self.surface).unwrap().data
    }

    fn apply(&mut self, x: u32, y: u32, patch: &Self, pool: &Pool) -> io::Result<()> {
        if x + patch.width > self.width || y + patch.height > self.height {
            return Err(invalid("Desktop region falls outside the current canvas"));
        }
        if Arc::get_mut(&mut self.surface).is_none() {
            let mut next = Self::allocate(self.width, self.height, pool)?;
            next.unique_pixels().copy_from_slice(&self.surface.data);
            *self = next;
        }
        let stride = self.width as usize * 4;
        let start = y as usize * stride + x as usize * 4;
        let dst = &mut self.unique_pixels()[start..];
        for (src, row) in patch
            .pixels()
            .chunks_exact(patch.width as usize * 4)
            .zip(dst.chunks_mut(stride))
        {
            row[..src.len()].copy_from_slice(src);
        }
        Ok(())
    }
}

/// Test availability before stream negotiation. Missing or unverified runtime
/// files disable H.264 and leave the JPEG path operational.
pub fn h264_available() -> bool {
    ffmpeg::available()
}

/// Check the pinned runtime and the baseline H.264 encoder and decoder.
pub use ffmpeg::check_runtime;

/// Construct a fresh decoder at stream start and every codec, geometry,
/// desktop or transition-video boundary. Never carry a canvas across them.
pub struct Decoder {
    h264: Option<ffmpeg::H264>,
    regions: bool,
    canvas: Option<Frame>,
    pool: Pool,
    _runtime: Arc<gdi::Runtime>,
}

impl Decoder {
    pub fn new(h264: bool, jpeg_regions: bool) -> io::Result<Self> {
        Ok(Self {
            h264: h264.then(ffmpeg::H264::new).transpose()?,
            regions: jpeg_regions,
            canvas: None,
            pool: Pool::default(),
            _runtime: gdi::Runtime::acquire()?,
        })
    }

    /// Decode one wire packet. A buffered H.264 packet needs an ACK even when
    /// the decoder returns None. Type 3 controls belong to the transport.
    pub fn decode(&mut self, kind: u8, payload: &[u8]) -> io::Result<Option<Frame>> {
        if payload.is_empty() || payload.len() > MAX_PACKET {
            return Err(invalid("Invalid video packet length"));
        }
        let image = match kind {
            1 => Some(gdi::jpeg(payload, &self.pool)?),
            2 => self
                .h264
                .as_mut()
                .ok_or_else(|| invalid("Unnegotiated H.264 video"))?
                .decode(payload, &self.pool)?,
            4 if self.regions && payload.len() > 4 => {
                let canvas = self
                    .canvas
                    .as_mut()
                    .ok_or_else(|| invalid("Region without a baseline"))?;
                let x = u16::from_be_bytes([payload[0], payload[1]]) as u32;
                let y = u16::from_be_bytes([payload[2], payload[3]]) as u32;
                let patch = gdi::jpeg(&payload[4..], &Pool::default())?;
                canvas.apply(x, y, &patch, &self.pool)?;
                return Ok(Some(canvas.clone()));
            }
            _ => return Err(invalid("Unexpected video packet")),
        };
        if self.regions && image.is_some() {
            self.canvas = image.clone();
        }
        Ok(image)
    }
}
