//! The installed desktop owns the modal loop. The two signed DLLs exchange
//! page updates directly, without activating a second workspace.
use crate::{
    installed::Installed,
    preferences::{Language, Preferences, Theme},
};
use std::{
    cell::Cell,
    ffi::{CStr, c_void},
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    ptr::null_mut,
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE, HWND},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::LibraryLoader::{
        GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    },
};

type Proc = unsafe extern "system" fn() -> isize;
type Open = unsafe extern "system" fn(*const u8, usize) -> *mut c_void;
type Close = unsafe extern "system" fn(*mut c_void);
type Step = unsafe extern "system" fn(*mut c_void, u64, *const u8, usize, *mut *const u8) -> i32;
type Dark = extern "system" fn() -> i32;
type Run = unsafe extern "system" fn(HWND, *mut c_void, Option<Step>, Option<Dark>) -> u32;

struct Module(HMODULE);

// SAFETY: LoadLibrary references are process-wide. The GUI thread owns each page.
unsafe impl Send for Module {}
unsafe impl Sync for Module {}

impl Drop for Module {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

impl Module {
    #[cfg(all(feature = "embedded", not(feature = "native-host")))]
    fn host_module(dir: &Path) -> io::Result<Self> {
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleHandleExW,
        };
        let path = dir.join("RemoteDebugger.FramePrep.dll");
        let _held = rd_update_job::pin_file(&path)?;
        let publisher = option_env!("RD_PUBLISHER_PIN").ok_or(io::ErrorKind::Unsupported)?;
        rd_update_job::verify_pinned(&path, publisher)?;
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // Acquire a reference to the actual DLL containing this code. Never
        // resolve an arbitrary DLL by basename or load a second host image.
        unsafe {
            let mut module = null_mut();
            if GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                Self::host_module as *const () as *const u16,
                &mut module,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let image = Self(module);
            if image.0 != GetModuleHandleW(wide.as_ptr()) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(image)
        }
    }

    fn load(dir: &Path, name: &str, hash: Option<&str>) -> io::Result<Self> {
        let publisher = option_env!("RD_PUBLISHER_PIN").ok_or(io::ErrorKind::Unsupported)?;
        let hash = hash.ok_or(io::ErrorKind::Unsupported)?;
        let path = dir.join(name);
        let held = rd_update_job::pin_file(&path)?;
        if rd_update_job::digest(&held)? != hash {
            return Err(io::ErrorKind::InvalidData.into());
        }
        rd_update_job::verify_pinned(&path, publisher)?;
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let base: Vec<_> = name.encode_utf16().chain([0]).collect();
        // Keep the verified file locked through loading. Reject a pre-existing
        // image with the same basename and resolve dependencies in System32.
        unsafe {
            if !GetModuleHandleW(base.as_ptr()).is_null() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            let module = LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(module))
        }
    }

    fn symbol(&self, name: &CStr) -> io::Result<Proc> {
        unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }.ok_or_else(io::Error::last_os_error)
    }
}

struct Api {
    open: Open,
    close: Close,
    step: Step,
    run: Run,
    _images: [Module; 2],
}

impl Api {
    fn bind(executable: &Path) -> io::Result<Self> {
        let dir = executable.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let folder = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)?;
        let info = folder.metadata()?;
        if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let notice = Module::load(
            dir,
            "RemoteDebugger.Notice.dll",
            option_env!("RD_NOTICE_SHA256"),
        )?;
        #[cfg(any(not(feature = "embedded"), feature = "native-host"))]
        let frame = Module::load(
            dir,
            "RemoteDebugger.FramePrep.dll",
            option_env!("RD_FRAME_PREP_SHA256"),
        )?;
        #[cfg(all(feature = "embedded", not(feature = "native-host")))]
        let frame = Module::host_module(dir)?;
        // SAFETY: the desktop embeds both signed file hashes and binds only the
        // matching maintenance exports from these exact modules.
        unsafe {
            use std::mem::transmute;
            Ok(Self {
                open: transmute::<Proc, Open>(frame.symbol(c"rd_maintenance_page_open")?),
                close: transmute::<Proc, Close>(frame.symbol(c"rd_maintenance_page_close")?),
                step: transmute::<Proc, Step>(frame.symbol(c"rd_maintenance_page_step")?),
                run: transmute::<Proc, Run>(notice.symbol(c"rd_maintenance_run")?),
                _images: [notice, frame],
            })
        }
    }
}

#[cfg(all(feature = "embedded", not(feature = "native-host")))]
pub(super) fn verify_host_module(host: &Path) -> io::Result<()> {
    Module::host_module(host.parent().ok_or(io::ErrorKind::InvalidInput)?).map(drop)
}

// Staging preflight resolves every symbol but never opens a page or starts a worker.
pub fn verify(executable: &Path) -> io::Result<()> {
    Api::bind(executable).map(drop)
}

thread_local! { static THEME: Cell<Theme> = const { Cell::new(Theme::System) }; }
extern "system" fn dark() -> i32 {
    THEME.get().dark().into()
}

pub struct Modules(&'static Api);

impl Modules {
    pub fn load(installed: &Installed) -> io::Result<Self> {
        // Closing a page cancels its workers asynchronously. Keep code resident
        // for the process lifetime, even after the last dialog is dismissed.
        static API: OnceLock<io::Result<Api>> = OnceLock::new();
        API.get_or_init(|| Api::bind(&installed.path))
            .as_ref()
            .map(Self)
            .map_err(|e| e.kind().into())
    }

    /// Call on the owner's GUI thread without holding a borrow of the workspace.
    pub fn show(
        self,
        owner: HWND,
        root: &Path,
        computer: &str,
        fingerprint: &str,
        prefs: Preferences,
    ) -> io::Result<()> {
        let language = match prefs.language.resolved() {
            Language::French => 1,
            Language::Spanish => 2,
            _ => 0,
        };
        let root = root.to_str().ok_or(io::ErrorKind::InvalidData)?;
        let bytes = serde_json::to_vec(&serde_json::json!({ "root":root, "computer":computer,
            "fingerprint":fingerprint, "language":language }))?;
        // SAFETY: run borrows the page and callbacks only until it returns.
        // Notice checks that the owner belongs to this process and thread.
        unsafe {
            let page = (self.0.open)(bytes.as_ptr(), bytes.len());
            if page.is_null() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let previous = THEME.replace(prefs.theme);
            let result = (self.0.run)(owner, page, Some(self.0.step), Some(dark));
            THEME.set(previous);
            (self.0.close)(page);
            if result != 1 {
                return Err(io::Error::other("Maintenance dialog unavailable"));
            }
        }
        Ok(())
    }
}
