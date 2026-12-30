//! H.264 playback and encoding using the same FFmpeg.GPL 20260918.1.0 build
//! as the Windows client. Bind only the verified Windows runtime binaries.
mod writer;
pub use writer::Writer;

use crate::{Frame, MAX_PIXELS, Pool, invalid};
use sha2::{Digest, Sha256};
use std::{
    ffi::{c_char, c_void},
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    ptr::{self, null, null_mut},
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::LibraryLoader::{
        GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    },
};

struct Module(HMODULE);

// SAFETY: LoadLibrary module references are process-wide. The immutable API
// holds the references for as long as any decoder can use its function table.
unsafe impl Send for Module {}
unsafe impl Sync for Module {}

impl Drop for Module {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

impl Module {
    fn load(dir: &Path, name: &str, hash: &str) -> io::Result<Self> {
        let path = dir.join(name);
        let mut file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let info = file.metadata()?;
        if !info.is_file()
            || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || info.len() > 128 * 1024 * 1024
        {
            return Err(invalid("Invalid codec runtime file"));
        }
        let mut digest = Sha256::new();
        io::copy(&mut file, &mut digest)?;
        if format!("{:X}", digest.finalize()) != hash {
            return Err(invalid("Unrecognized codec runtime hash"));
        }
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let basename: Vec<_> = name.encode_utf16().chain([0]).collect();
        // SAFETY: keep the file locked against replacement from verification
        // through loading. Dependencies are preloaded in order or in System32.
        // Refuse to bind to a different pre-existing module of the same name.
        unsafe {
            if !GetModuleHandleW(basename.as_ptr()).is_null() {
                return Err(invalid("Conflicting codec runtime already loaded"));
            }
            let module = LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(module))
        }
    }
}

// Only the leading public fields used by the pinned avcodec-63/avutil-61
// headers. FFmpeg always allocates and frees the complete native structures.
#[repr(C)]
struct Packet {
    buf: *mut c_void,
    pts: i64,
    dts: i64,
    data: *mut u8,
    size: i32,
}

#[repr(C)]
struct Picture {
    data: [*const u8; 8],
    linesize: [i32; 8],
    extended_data: *mut *mut u8,
    width: i32,
    height: i32,
    nb_samples: i32,
    format: i32,
    pict_type: i32,
    sample_aspect_ratio: [i32; 2],
    pts: i64,
}

type Ptr = *mut c_void;

macro_rules! api {
    ($($lib:ident.$name:ident : fn($($arg:ty),*) $(-> $ret:ty)?;)+) => {
        #[allow(non_snake_case)] // Field names are the DLL's exact exports.
        struct Runtime {
            $( $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?, )+
            _modules: [Module; 4],
        }
        impl Runtime {
            fn bind(modules: [Module; 4]) -> io::Result<Self> {
                let [codec, scale, _resample, util] = &modules;
                Ok(Self {
                    $($name: {
                        let module = match stringify!($lib) {
                            "codec" => codec, "scale" => scale, _ => util,
                        };
                        // SAFETY: each signature is from the exact pinned
                        // runtime above. Symbols cannot outlive their module.
                        unsafe {
                            let address = GetProcAddress(module.0, concat!(stringify!($name), "\0").as_ptr())
                                .ok_or_else(|| invalid("Missing FFmpeg codec export"))?;
                            std::mem::transmute::<unsafe extern "system" fn() -> isize,
                                unsafe extern "C" fn($($arg),*) $(-> $ret)?>(address)
                        }
                    },)+
                    _modules: modules,
                })
            }
        }
    };
}

api! {
    codec.avcodec_find_decoder_by_name: fn(*const c_char) -> Ptr;
    codec.avcodec_find_encoder_by_name: fn(*const c_char) -> Ptr;
    codec.avcodec_alloc_context3: fn(Ptr) -> Ptr;
    codec.avcodec_open2: fn(Ptr, Ptr, *mut Ptr) -> i32;
    codec.avcodec_free_context: fn(*mut Ptr);
    codec.av_packet_alloc: fn() -> *mut Packet;
    codec.av_packet_free: fn(*mut *mut Packet);
    codec.av_packet_unref: fn(*mut Packet);
    codec.av_new_packet: fn(*mut Packet, i32) -> i32;
    codec.avcodec_send_packet: fn(Ptr, *const Packet) -> i32;
    codec.avcodec_receive_frame: fn(Ptr, *mut Picture) -> i32;
    codec.avcodec_send_frame: fn(Ptr, *const Picture) -> i32;
    codec.avcodec_receive_packet: fn(Ptr, *mut Packet) -> i32;
    util.av_frame_alloc: fn() -> *mut Picture;
    util.av_frame_get_buffer: fn(*mut Picture, i32) -> i32;
    util.av_frame_make_writable: fn(*mut Picture) -> i32;
    util.av_frame_free: fn(*mut *mut Picture);
    util.av_frame_unref: fn(*mut Picture);
    util.av_get_pix_fmt: fn(*const c_char) -> i32;
    util.av_opt_set_int: fn(Ptr, *const c_char, i64, i32) -> i32;
    util.av_opt_set: fn(Ptr, *const c_char, *const c_char, i32) -> i32;
    scale.sws_getCachedContext: fn(Ptr, i32, i32, i32, i32, i32, i32, i32, Ptr, Ptr, *const f64) -> Ptr;
    scale.sws_scale: fn(Ptr, *const *const u8, *const i32, i32, i32, *const *mut u8, *const i32) -> i32;
    scale.sws_freeContext: fn(Ptr);
}

impl Runtime {
    fn load() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        // The signed service is installed one directory below the desktop.
        // Both roles use only the immutable, digest-checked codec set.
        let dir = if exe.file_name().is_some_and(|s| {
            s.eq_ignore_ascii_case(std::ffi::OsStr::new("RemoteDebugger.Support.exe"))
        }) && exe
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|s| s.eq_ignore_ascii_case(std::ffi::OsStr::new("Support")))
        {
            exe.parent()
                .and_then(Path::parent)
                .ok_or_else(|| invalid("Invalid service path"))?
                .join("codecs")
        } else {
            exe.with_file_name("codecs")
        };
        let folder = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&dir)?;
        let info = folder.metadata()?;
        if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid("Invalid codec runtime location"));
        }
        let util = Module::load(
            &dir,
            "avutil-61.dll",
            "FB898993A1FFDB21B90E07EACB6884CB992A471FCC644C6C6AD4213154D99123",
        )?;
        let resample = Module::load(
            &dir,
            "swresample-7.dll",
            "35366620AC0AADF659909D82ACAA734B568BC0F84DF5D8B6BBFB3496D2470653",
        )?;
        let scale = Module::load(
            &dir,
            "swscale-10.dll",
            "8EA5CE6ED03646F1C3EA1B6D99DE999EA377AF989AEA9CC97EAEF3F0A0B12B06",
        )?;
        let codec = Module::load(
            &dir,
            "avcodec-63.dll",
            "0910CA1CBB39E56824F03393465F2C7A003E08AB2D973B634A49CD375073E86C",
        )?;
        Self::bind([codec, scale, resample, util])
    }

    fn get() -> io::Result<&'static Self> {
        static RUNTIME: OnceLock<io::Result<Runtime>> = OnceLock::new();
        RUNTIME
            .get_or_init(Self::load)
            .as_ref()
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))
    }
}

pub fn available() -> bool {
    H264::new().is_ok()
}

pub fn check_runtime() -> io::Result<()> {
    let api = Runtime::get()?;
    // SAFETY: pinned library and static, NUL-terminated codec name.
    if unsafe { (api.avcodec_find_encoder_by_name)(c"libx264".as_ptr()) }.is_null() {
        return Err(invalid(
            "The FFmpeg runtime is missing the libx264 encoder.",
        ));
    }
    H264::new().map(drop)
}

const EAGAIN: i32 = -11;
const EOF: i32 = -i32::from_le_bytes(*b"EOF ");

struct NativeCodec {
    api: &'static Runtime,
    context: Ptr,
    packet: *mut Packet,
    frame: *mut Picture,
    scaler: Ptr,
    bgra: i32,
}

pub struct H264(NativeCodec);

// SAFETY: this software decoder owns all four native objects. No callbacks
// or thread-affine GPU resources are used and decoding requires &mut self.
unsafe impl Send for H264 {}

fn check(code: i32) -> io::Result<()> {
    if code < 0 {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("H.264 codec operation failed ({code})"),
        ))
    } else {
        Ok(())
    }
}

impl NativeCodec {
    fn allocate(api: &'static Runtime, codec: Ptr) -> io::Result<Self> {
        // SAFETY: all allocations are checked before use and released by Drop,
        // including partially initialized contexts on early return.
        unsafe {
            if codec.is_null() {
                return Err(invalid("H.264 codec is unavailable"));
            }
            let decoder = Self {
                api,
                context: (api.avcodec_alloc_context3)(codec),
                packet: (api.av_packet_alloc)(),
                frame: (api.av_frame_alloc)(),
                scaler: null_mut(),
                bgra: (api.av_get_pix_fmt)(c"bgra".as_ptr()),
            };
            if decoder.context.is_null()
                || decoder.packet.is_null()
                || decoder.frame.is_null()
                || decoder.bgra < 0
            {
                return Err(io::Error::other("Cannot allocate H.264 codec"));
            }
            Ok(decoder)
        }
    }
}

impl H264 {
    pub fn new() -> io::Result<Self> {
        let api = Runtime::get()?;
        // SAFETY: this is a software decoder with a bounded output size.
        unsafe {
            let codec = (api.avcodec_find_decoder_by_name)(c"h264".as_ptr());
            let decoder = NativeCodec::allocate(api, codec)?;
            check((api.av_opt_set_int)(
                decoder.context,
                c"max_pixels".as_ptr(),
                MAX_PIXELS.into(),
                0,
            ))?;
            check((api.av_opt_set_int)(
                decoder.context,
                c"threads".as_ptr(),
                1,
                0,
            ))?;
            check((api.avcodec_open2)(decoder.context, codec, null_mut()))?;
            Ok(Self(decoder))
        }
    }

    pub fn decode(&mut self, data: &[u8], pool: &Pool) -> io::Result<Option<Frame>> {
        self.0.decode(data, pool)
    }
}

impl NativeCodec {
    fn decode(&mut self, data: &[u8], pool: &Pool) -> io::Result<Option<Frame>> {
        let api = self.api;
        // SAFETY: data length is bounded by the protocol. av_new_packet
        // allocates that many writable bytes plus FFmpeg's input padding.
        unsafe {
            check((api.av_new_packet)(self.packet, data.len() as i32))?;
            ptr::copy_nonoverlapping(data.as_ptr(), (*self.packet).data, data.len());
            let sent = (api.avcodec_send_packet)(self.context, self.packet);
            (api.av_packet_unref)(self.packet);
            check(sent)?;
            let status = (api.avcodec_receive_frame)(self.context, self.frame);
            if matches!(status, EAGAIN | EOF) {
                return Ok(None);
            }
            check(status)?;
            let result = self.convert(pool);
            (api.av_frame_unref)(self.frame);
            result.map(Some)
        }
    }

    fn convert(&mut self, pool: &Pool) -> io::Result<Frame> {
        // SAFETY: FFmpeg owns the valid source planes until av_frame_unref.
        // The output surface is exclusive, checked for dimensions, tightly
        // packed with additional SIMD padding after its last display row.
        unsafe {
            let pic = &*self.frame;
            let (w, h) = (pic.width, pic.height);
            let mut output = Frame::allocate(w as u32, h as u32, pool)?;
            self.scaler = (self.api.sws_getCachedContext)(
                self.scaler,
                w,
                h,
                pic.format,
                w,
                h,
                self.bgra,
                1,
                null_mut(),
                null_mut(),
                null(), // SWS_FAST_BILINEAR
            );
            if self.scaler.is_null() {
                return Err(invalid("Cannot create H.264 pixel converter"));
            }
            let mut dst = [null_mut(); 8];
            dst[0] = output.unique_pixels().as_mut_ptr();
            let stride = [w * 4, 0, 0, 0, 0, 0, 0, 0];
            let lines = (self.api.sws_scale)(
                self.scaler,
                pic.data.as_ptr(),
                pic.linesize.as_ptr(),
                0,
                h,
                dst.as_ptr(),
                stride.as_ptr(),
            );
            if lines != h {
                return Err(invalid("Incomplete H.264 surface"));
            }
            Ok(output)
        }
    }
}

impl Drop for NativeCodec {
    fn drop(&mut self) {
        // SAFETY: all objects are uniquely owned. FFmpeg accepts null pointers
        // for resources that could not be allocated or initialized.
        unsafe {
            (self.api.sws_freeContext)(self.scaler);
            (self.api.av_frame_free)(&mut self.frame);
            (self.api.av_packet_free)(&mut self.packet);
            (self.api.avcodec_free_context)(&mut self.context);
        }
    }
}
