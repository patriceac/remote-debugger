//! WinForms used GDI+ to load JPEGs and render PictureBox frames. Use the same
//! native implementation and premultiplied pixel layout without System.Drawing.
use crate::{Frame, Pool, invalid, size};
use std::{
    ffi::c_void,
    io,
    ptr::{null, null_mut},
    sync::{Arc, Mutex, Weak},
};
use windows_sys::{
    Win32::{
        Graphics::GdiPlus as gp,
        UI::Shell::{IStream_Read, IStream_Reset, IStream_Size, SHCreateMemStream},
    },
    core::GUID,
};

pub const PARGB: i32 = 0x000e_200b; // PixelFormat32bppPARGB in GdiplusPixelFormats.h

pub fn check(status: gp::Status) -> io::Result<()> {
    if status == gp::Ok {
        Ok(())
    } else {
        Err(io::Error::other(format!("GDI+ returned status {status}")))
    }
}

pub struct Runtime(usize);

impl Runtime {
    pub fn acquire() -> io::Result<Arc<Self>> {
        static INSTANCE: Mutex<Weak<Runtime>> = Mutex::new(Weak::new());
        let mut current = INSTANCE.lock().unwrap();
        if let Some(active) = current.upgrade() {
            return Ok(active);
        }
        let mut token = 0;
        let input = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: 1,
            ..Default::default()
        };
        // SAFETY: token, input and the optional null output follow GDI+ startup.
        check(unsafe { gp::GdiplusStartup(&mut token, &input, null_mut()) })?;
        let active = Arc::new(Self(token));
        *current = Arc::downgrade(&active);
        Ok(active)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: the last decoder or painter has released all GDI+ objects.
        unsafe { gp::GdiplusShutdown(self.0) }
    }
}

pub struct Owned<T>(pub *mut T, unsafe extern "system" fn(*mut T) -> gp::Status);

impl<T> Owned<T> {
    /// The caller must pass a matching GDI+ constructor and destructor.
    pub unsafe fn new(
        create: impl FnOnce(*mut *mut T) -> gp::Status,
        release: unsafe extern "system" fn(*mut T) -> gp::Status,
    ) -> io::Result<Self> {
        let mut ptr = null_mut();
        check(create(&mut ptr))?;
        if ptr.is_null() {
            return Err(io::Error::other("GDI+ returned a null object"));
        }
        Ok(Self(ptr, release))
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        // SAFETY: the destructor matches the unique object returned in new().
        unsafe { (self.1)(self.0) };
    }
}

struct MemoryStream(*mut c_void);

impl Drop for MemoryStream {
    fn drop(&mut self) {
        // SAFETY: an IStream starts with the three IUnknown slots. The GDI+
        // image is dropped before we release our SHCreateMemStream reference.
        #[repr(C)]
        struct Unknown {
            query: *const c_void,
            add_ref: *const c_void,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
        }
        unsafe {
            let vtable = *self.0.cast::<*const Unknown>();
            ((*vtable).release)(self.0);
        }
    }
}

// Bound the decoded surface before passing even a small compressed stream to
// the OS decoder. Reject malformed segment sizes and non-JPEG image formats.
pub(super) fn dimensions(mut bytes: &[u8]) -> Option<(u32, u32)> {
    bytes = bytes.strip_prefix(&[0xff, 0xd8])?;
    while bytes.first() == Some(&0xff) {
        while bytes.first() == Some(&0xff) {
            bytes = &bytes[1..];
        }
        let (&kind, rest) = bytes.split_first()?;
        if matches!(kind, 0x00 | 0xd8..=0xda) {
            return None;
        }
        let len = u16::from_be_bytes(rest.get(..2)?.try_into().ok()?) as usize;
        let segment = rest.get(2..len)?;
        if matches!(kind, 0xc0..=0xc2) {
            let height = u16::from_be_bytes(segment.get(1..3)?.try_into().ok()?) as u32;
            let width = u16::from_be_bytes(segment.get(3..5)?.try_into().ok()?) as u32;
            return Some((width, height));
        }
        bytes = &rest[len..];
    }
    None
}

pub fn jpeg(payload: &[u8], pool: &Pool) -> io::Result<Frame> {
    let (width, height) = dimensions(payload).ok_or_else(|| invalid("Missing JPEG size"))?;
    size(width, height)?;
    // SAFETY: the decoder holds a GDI+ Runtime. Payload is bounded to one RD
    // packet, and the stream outlives the GDI+ image. LockBits writes directly
    // into the newly allocated, exclusive width*height*4 byte destination.
    unsafe {
        let stream = SHCreateMemStream(payload.as_ptr(), payload.len() as u32);
        if stream.is_null() {
            return Err(io::Error::other("Cannot allocate JPEG input stream"));
        }
        let stream = MemoryStream(stream);
        let image = Owned::new(
            |out| gp::GdipCreateBitmapFromStream(stream.0, out.cast()),
            gp::GdipDisposeImage,
        )?;
        let (mut w, mut h) = (0, 0);
        check(gp::GdipGetImageWidth(image.0, &mut w))?;
        check(gp::GdipGetImageHeight(image.0, &mut h))?;
        if (w, h) != (width, height) {
            return Err(invalid("JPEG geometry changed during decode"));
        }
        let mut target = Frame::allocate(width, height, pool)?;
        let buffer = target.unique_pixels().as_mut_ptr().cast();
        let stride = width as i32 * 4;
        let mut lock = gp::BitmapData {
            Width: width,
            Height: height,
            Stride: stride,
            PixelFormat: PARGB,
            Scan0: buffer,
            Reserved: 0,
        };
        let flags = (gp::ImageLockModeRead | gp::ImageLockModeUserInputBuf) as u32;
        check(gp::GdipBitmapLockBits(
            image.0.cast(),
            null(),
            flags,
            PARGB,
            &mut lock,
        ))?;
        let valid = lock.Scan0 == buffer
            && lock.Stride == stride
            && lock.Width == width
            && lock.Height == height;
        check(gp::GdipBitmapUnlockBits(image.0.cast(), &mut lock))?;
        if !valid {
            return Err(invalid("Invalid JPEG surface"));
        }
        Ok(target)
    }
}

/// Use the same Windows JPEG encoder, quality clamp and downscale filter as
/// the WinForms implementation. Region coordinates are in source pixels.
pub fn encode(
    frame: &Frame,
    crop: Option<[u32; 4]>,
    width: u32,
    height: u32,
    quality: u32,
) -> io::Result<Vec<u8>> {
    if size(frame.width, frame.height)? != frame.pixels().len() {
        return Err(invalid("Inconsistent source dimensions"));
    }
    size(width, height)?;
    // SAFETY: this opaque viewer frame owns the validated packed buffer.
    unsafe {
        encode_scan(
            frame.pixels().as_ptr(),
            frame.width as i32 * 4,
            [frame.width, frame.height],
            PARGB,
            crop,
            [width, height],
            quality,
        )
    }
    .map(|(bytes, _)| bytes)
    .map_err(|e| {
        if e.kind() == io::ErrorKind::FileTooLarge {
            invalid("Invalid encoded image size or image exceeds 2 MiB")
        } else {
            e
        }
    })
}

/// Encode a locked Windows bitmap, preserving its original alpha semantics.
/// The dimensions describe an existing crop if the caller selected a region.
/// Timing covers only the JPEG save, not downscaling or packet copying.
///
/// # Safety
/// Scan0 must point to the first logical row of a live GDI+ read lock, with
/// height rows of width * 4 accessible bytes separated by the signed stride.
pub unsafe fn encode_bitmap_jpeg(
    scan0: *const u8,
    stride: i32,
    [sw, sh]: [i32; 2],
    alpha: bool,
    [w, h]: [i32; 2],
    quality: i32,
) -> io::Result<(Vec<u8>, f64)> {
    const RGB: i32 = 0x0002_2009;
    const ARGB: i32 = 0x0026_200a;
    if scan0.is_null()
        || stride % 4 != 0
        || !(1..=sw).contains(&w)
        || !(1..=sh).contains(&h)
        || stride.unsigned_abs() / 4 < sw as u32
        || (stride.unsigned_abs() as u64) * sh as u64 > isize::MAX as u64
    {
        return Err(invalid("Invalid locked JPEG surface"));
    }
    let _runtime = Runtime::acquire()?;
    // SAFETY: the owner holds the bitmap lock until encoding has finished.
    unsafe {
        encode_scan(
            scan0,
            stride,
            [sw as u32, sh as u32],
            if alpha { ARGB } else { RGB },
            None,
            [w as u32, h as u32],
            quality.clamp(30, 95) as u32,
        )
    }
}

unsafe fn encode_scan(
    scan0: *const u8,
    stride: i32,
    [source_width, source_height]: [u32; 2],
    format: i32,
    crop: Option<[u32; 4]>,
    [width, height]: [u32; 2],
    quality: u32,
) -> io::Result<(Vec<u8>, f64)> {
    const JPEG: GUID = GUID::from_u128(0x557cf401_1a04_11d3_9a73_0000f81ef32e);
    const RGB24: i32 = 0x0002_1808;
    let (w, h) = (width as i32, height as i32);
    let (sw, sh) = (source_width as i32, source_height as i32);
    // SAFETY: the source remains immutable and live throughout the call.
    // Crops are checked against the outer dimensions before cloning. A resized
    // destination is owned by GDI+ and closed after its Graphics object.
    unsafe {
        let source = Owned::new(
            |out| gp::GdipCreateBitmapFromScan0(sw, sh, stride, format, scan0, out.cast()),
            gp::GdipDisposeImage,
        )?;
        let image = if let Some([x, y, cw, ch]) = crop {
            if (cw, ch) != (width, height)
                || x.saturating_add(cw) > source_width
                || y.saturating_add(ch) > source_height
            {
                return Err(invalid("Invalid JPEG crop"));
            }
            Owned::new(
                |out| {
                    gp::GdipCloneBitmapAreaI(
                        x as i32,
                        y as i32,
                        w,
                        h,
                        format,
                        source.0.cast(),
                        out.cast(),
                    )
                },
                gp::GdipDisposeImage,
            )?
        } else if (w, h) != (sw, sh) {
            let resized = Owned::new(
                |out| gp::GdipCreateBitmapFromScan0(w, h, 0, RGB24, null(), out.cast()),
                gp::GdipDisposeImage,
            )?;
            let g = Owned::new(
                |out| gp::GdipGetImageGraphicsContext(resized.0, out),
                gp::GdipDeleteGraphics,
            )?;
            check(gp::GdipSetInterpolationMode(
                g.0,
                gp::InterpolationModeHighQualityBilinear,
            ))?;
            check(gp::GdipDrawImageRectI(g.0, source.0, 0, 0, w, h))?;
            resized
        } else {
            source
        };
        let stream = SHCreateMemStream(null(), 0);
        if stream.is_null() {
            return Err(io::Error::other("Cannot allocate JPEG output stream"));
        }
        let stream = MemoryStream(stream);
        let mut quality = quality.clamp(30, 95);
        let params = gp::EncoderParameters {
            Count: 1,
            Parameter: [gp::EncoderParameter {
                Guid: gp::EncoderQuality,
                NumberOfValues: 1,
                Type: gp::EncoderParameterValueTypeLong as u32,
                Value: (&raw mut quality).cast(),
            }],
        };
        let start = std::time::Instant::now();
        check(gp::GdipSaveImageToStream(image.0, stream.0, &JPEG, &params))?;
        let jpeg_ms = start.elapsed().as_secs_f64() * 1000.0;
        let mut len = 0;
        if IStream_Size(stream.0, &mut len) != 0 || len == 0 {
            return Err(invalid("Invalid encoded image size or image exceeds 2 MiB"));
        }
        if len > 2 * 1024 * 1024 {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        let mut data = vec![0; len as usize];
        if IStream_Reset(stream.0) != 0
            || IStream_Read(stream.0, data.as_mut_ptr().cast(), len as u32) != 0
        {
            return Err(io::Error::other("Failed to read encoded JPEG"));
        }
        Ok((data, jpeg_ms))
    }
}
