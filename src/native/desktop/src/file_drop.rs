//! Physical local CF_HDROP uploads and copy-only virtual Explorer downloads.
use super::virtual_drop::Selection;
use super::*;
use std::collections::VecDeque;
use std::ptr::null_mut;
use windows_sys::{
    Win32::{
        Foundation::{POINT, RECT},
        Graphics::Gdi::*,
        Storage::FileSystem::GetDriveTypeW,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, HiDpi::GetDpiForWindow},
    },
    core::w,
};

#[derive(Clone)]
enum Target {
    Directory(String, Option<rd_controller::DesktopDrop>),
    Picture(i32, i32),
}

#[derive(Clone)]
pub(super) struct Batch {
    target: Target,
    files: Arc<[PathBuf]>,
    computer: String,
    generation: i64,
    desktop: i64,
}

#[derive(Default)]
pub(super) struct Drops {
    current: Option<Batch>,
    waiting: VecDeque<Batch>,
    window: Option<TransferWindow>,
    discard: bool,
    pub(super) exporting: bool,
    pub(super) viewer_pending: bool,
}

impl Drops {
    pub(super) fn busy(&self) -> bool {
        self.current.is_some() || !self.waiting.is_empty() || self.exporting
    }

    fn next_batch(&mut self) -> Option<Batch> {
        // A paused batch owns the head until it succeeds or is dismissed.
        if self.current.is_some() || self.window.is_some() {
            return None;
        }
        self.waiting.pop_front()
    }

    pub(super) fn resolved(
        &mut self,
        directory: String,
        position: Option<rd_controller::DesktopDrop>,
    ) {
        if let Some(batch) = &mut self.current {
            // A retry is tied to the directory the user confirmed, never
            // whatever window happens to be under the previous mouse point.
            batch.target = Target::Directory(directory, position);
        }
    }
    pub(super) fn listed(&self, names: Vec<String>) {
        if let Some(window) = &self.window {
            window.list(&names)
        }
    }
    pub(super) fn item(&self, i: usize, complete: bool) {
        if let Some(window) = &self.window {
            window.state(
                i,
                if complete && self.exporting {
                    "DownloadVerified"
                } else if complete {
                    "UploadVerified"
                } else {
                    "Running"
                },
            )
        }
    }
    pub(super) fn skipped(&self, rows: &[usize]) {
        if let Some(window) = &self.window {
            for &i in rows {
                window.state(i, "TransferSkipped");
            }
        }
    }
    pub(super) fn finish(&mut self, done: bool, details: &str) {
        if self.discard {
            *self = Self::default();
        } else if done {
            self.current = None;
            self.window = None;
            self.exporting = false;
        } else if let Some(window) = &mut self.window {
            let resolved = self
                .current
                .as_ref()
                .is_some_and(|b| matches!(b.target, Target::Directory(..)));
            window.pause(details, resolved);
            self.exporting = false;
        } else {
            *self = Self::default();
        }
    }

    pub(super) fn placement_warning(&mut self, details: &str) {
        // The copy already succeeded. Never retry it or block later batches.
        self.current = None;
        self.finish(!self.waiting.is_empty(), details);
    }
}

struct Dropped(HDROP);
impl Drop for Dropped {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DragFinish(self.0) }
        }
    }
}

fn display_safe(value: &str) -> bool {
    !value
        .chars()
        .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

fn source_name(value: &str) -> bool {
    absolute(value)
        && value.len() > 3
        && display_safe(value)
        && value[3..].split(['\\', '/']).all(valid_part)
        && value.encode_utf16().count() <= 259
}

impl Dropped {
    fn files(&self) -> io::Result<Vec<PathBuf>> {
        let n = unsafe { DragQueryFileW(self.0, u32::MAX, null_mut(), 0) };
        if !(1..=256).contains(&n) {
            return Err(invalid());
        }
        let mut files = Vec::with_capacity(n as usize);
        let mut names = HashSet::new();
        for index in 0..n {
            let len = unsafe { DragQueryFileW(self.0, index, null_mut(), 0) };
            if !(1..=259).contains(&len) {
                return Err(invalid());
            }
            let mut raw = vec![0u16; len as usize + 1];
            if unsafe { DragQueryFileW(self.0, index, raw.as_mut_ptr(), len + 1) } != len {
                return Err(invalid());
            }
            let value = String::from_utf16(&raw[..len as usize]).map_err(|_| invalid())?;
            if !source_name(&value) {
                return Err(invalid());
            }
            let path = PathBuf::from(value);
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(invalid)?;
            if !names.insert(name.to_uppercase()) {
                return Err(invalid());
            }
            files.push(path);
        }
        Ok(files)
    }
}

impl Files {
    pub(crate) fn viewer_drag_pending(&self) -> bool {
        self.drops.viewer_pending
    }

    fn drop_directory(&self, x: i32, y: i32) -> Option<String> {
        if !self.drop_ready() || !self.grid.contains(x, y) || y < self.grid.1 + HEADER {
            return None;
        }
        let row = ((y - self.grid.1 - HEADER) / ROW) as usize;
        let folder = (row < self.capacity)
            .then(|| self.rows.get(self.first + row))
            .flatten()
            .filter(|r| r.folder);
        Some(folder.map_or(&self.directory, |r| &r.path).clone())
    }
}

#[derive(Clone, Copy, Default)]
struct DropGate {
    view_only: bool,
    phone: bool,
    hidden: bool,
    connected: bool,
    desktop: i64,
    authorized: Option<i64>,
}
impl DropGate {
    fn allows(self) -> bool {
        !self.view_only
            && !self.phone
            && !self.hidden
            && self.connected
            && self.desktop >= 0
            && self.authorized == Some(self.desktop)
    }
}

impl App {
    pub(crate) fn export_viewer(
        &mut self,
        x: i32,
        y: i32,
        press: std::sync::mpsc::Receiver<()>,
        target: rd_controller::InputTarget,
    ) -> bool {
        self.export_files(Selection::Viewer(x, y, press, target));
        self.view.files.viewer_drag_pending()
    }

    fn can_receive_drop(&self) -> bool {
        let v = &self.view;
        if self.closing || v.dropdown.is_some() || v.chat.open || !self.may_browse() {
            return false;
        }
        let Some(p) = &self.playback else {
            return false;
        };
        let session = v.files.scope.as_ref().unwrap_or(&p.session);
        DropGate {
            view_only: self.view_only || v.viewer.view_only,
            phone: v.viewer.phone,
            hidden: self.minimized
                || self.local.hidden_since.is_some()
                || unsafe {
                    IsIconic(self.hwnd) != 0
                        || IsWindowVisible(self.hwnd) == 0
                        || IsWindowEnabled(self.hwnd) == 0
                },
            connected: v.status.connected
                && !v.status.ending
                && !v.viewer.retry
                && v.viewer.files_allowed(),
            desktop: v.viewer.desktop,
            authorized: session.desktop_generation().ok(),
        }
        .allows()
    }
    pub(super) fn allow_drop(&self) -> bool {
        !self.view.files.drops.busy() && self.accept_upload()
    }

    fn accept_upload(&self) -> bool {
        let v = &self.view;
        if !matches!(v.page, Page::Screen | Page::Files)
            || v.files.drops.exporting
            || v.files.drops.discard
            || (v.files.cancel.is_some() && v.files.drops.current.is_none())
            || !self.can_receive_drop()
        {
            return false;
        }
        match v.page {
            Page::Files => v.files.drop_ready() && v.files.drag.is_none(),
            Page::Screen => {
                v.status.streaming
                    && v.viewer.input_allowed
                    && v.viewer.prefs.control
                    && self.playback.as_ref().is_some_and(|p| {
                        p.fresh()
                            && p.picture.as_ref().is_some_and(|pic| {
                                !pic.signed_out
                                    && !pic.transition
                                    && pic.input_target.is_some()
                                    && pic.generation == v.viewer.desktop
                            })
                    })
            }
            _ => false,
        }
    }

    pub(super) fn export_files(&mut self, selection: Selection) {
        if !self.allow_drop() {
            return;
        }
        let viewer_pending = matches!(selection, Selection::Viewer(..));
        self.begin_file(Task::Export(selection, self.view.root.join("drag-cache")));
        if self.view.files.cancel.is_some() {
            self.view.files.drops = Drops {
                exporting: true,
                viewer_pending,
                ..Default::default()
            };
        }
    }

    pub(super) fn arm_export(&mut self, names: Vec<String>, ack: Sender<()>) {
        if self.view.files.drops.viewer_pending {
            // The input worker has acknowledged Escape before we release
            // the remote button. Never let a local drop move the source.
            self.release_keys();
            self.view.files.drops.viewer_pending = false;
        }
        if !self.can_receive_drop()
            || !down(VK_LBUTTON)
            || unsafe { GetForegroundWindow() } != self.hwnd
        {
            return;
        }
        let Ok(window) = TransferWindow::new(self.hwnd, self.view.language, self.dark) else {
            return;
        };
        window.list(&names);
        self.view.files.transfer.details = self.view.language.text("DropInExplorer").into();
        self.view.files.drops.window = Some(window);
        let _ = ack.send(());
    }

    fn destination(&self, point: POINT) -> Option<Target> {
        if !self.accept_upload() {
            return None;
        }
        let scale = |v: i32| (v as i64 * 96 / self.dpi.max(1) as i64) as i32;
        let (x, y) = (scale(point.x), scale(point.y));
        let v = &self.view;
        if v.page == Page::Files {
            return v
                .files
                .drop_directory(x, y)
                .map(|path| Target::Directory(path, None));
        }
        if (v.full && y < v.viewer.bar) || v.hit(x, y).is_some() {
            return None;
        }
        let picture = self.playback.as_ref()?.picture.as_ref()?;
        let b = v.viewer_area.scaled(self.dpi);
        let (x, y) = crate::input::map_pixel(
            Rect(b.left, b.top, b.right - b.left, b.bottom - b.top),
            (picture.frame.width as i32, picture.frame.height as i32),
            &picture.geometry,
            point.x,
            point.y,
        )?;
        Some(Target::Picture(x, y))
    }

    /// The caller passes only WPARAM from WM_DROPFILES on this window.
    pub fn file_drop(&mut self, wp: usize) {
        let dropped = Dropped(wp as HDROP);
        let mut point = POINT::default();
        if dropped.0.is_null() || unsafe { DragQueryPoint(dropped.0, &mut point) } == 0 {
            return;
        }
        let Some(target) = self.destination(point) else {
            return;
        };
        let files = match dropped.files() {
            Ok(paths) => paths,
            Err(_) => {
                self.view.status.message = self.view.text("CannotReadCheckPath").into();
                self.view.files.transfer.details = self.view.status.message.clone();
                self.dirty = true;
                return;
            }
        };
        drop(dropped);
        let batch = Batch {
            files: files.into(),
            target,
            computer: self.view.status.remote.clone(),
            generation: self.local.generation,
            desktop: self.view.viewer.desktop,
        };
        let drops = &mut self.view.files.drops;
        if drops.busy() {
            drops.waiting.push_back(batch);
            if let Some(window) = &drops.window {
                window.queued(drops.waiting.len());
            }
        } else {
            self.start_drop(batch)
        }
    }

    fn start_drop(&mut self, batch: Batch) {
        if !self.can_receive_drop()
            || self.view.files.cancel.is_some()
            || self.local.generation != batch.generation
            || self.view.viewer.desktop != batch.desktop
            || self.view.status.remote != batch.computer
            || !self
                .playback
                .as_ref()
                .is_some_and(|p| p.session.desktop_generation().ok() == Some(batch.desktop))
        {
            return;
        }
        let Ok(window) = TransferWindow::new(self.hwnd, self.view.language, self.dark) else {
            self.view.status.message = self.view.text("CannotReadCheckPath").into();
            self.dirty = true;
            return;
        };
        let drops = &mut self.view.files.drops;
        window.queued(drops.waiting.len());
        drops.current = Some(batch.clone());
        drops.window = Some(window);
        self.begin_file(Task::Drop(batch));
        if self.view.files.cancel.is_none() {
            self.view.files.drops = Drops::default();
        }
    }

    /// Keep incoming batches on the same desktop and run only one worker at a time.
    pub fn file_drop_target(&mut self) {
        // A paused operation is still owned by the original signed-in desktop.
        // Clear it even when a session change produced no worker reply.
        let v = &self.view;
        if let Some(scope) = &v.files.scope
            && (v.files.drops.busy() || v.files.cancel.is_some() || v.page == Page::Files)
            && (!v.status.connected
                || v.status.ending
                || self.playback.is_none()
                || !v.viewer.files_allowed()
                || scope.desktop_generation().ok() != Some(v.viewer.desktop)
                || (v.files.drops.busy()
                    && (self.view_only || v.viewer.view_only || v.viewer.phone)))
        {
            self.view.files.reset();
            self.dirty = true;
        }
        if self.view.files.cancel.is_none()
            && self.can_receive_drop()
            && let Some(batch) = self.view.files.drops.next_batch()
        {
            self.start_drop(batch);
        }
        let enabled = self.accept_upload();
        unsafe {
            let accepts =
                GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) & WS_EX_ACCEPTFILES as isize != 0;
            if accepts != enabled {
                DragAcceptFiles(self.hwnd, enabled as i32)
            }
        }
        let f = &mut self.view.files;
        // A completed export can leave a skipped-items report open. Its
        // Close button must never cancel a later file-picker transfer.
        if !f.drops.busy() && f.cancel.is_some() {
            f.drops = Drops::default();
        }
        let Some(w) = &mut f.drops.window else { return };
        let command = w.take_command();
        if command == CLOSE || command == STOP {
            if command == CLOSE {
                f.drops.discard = true;
            }
            if f.cancel.is_some() && !f.loading {
                f.stop();
            } else if command == CLOSE {
                f.drops = Drops::default();
            }
            return;
        }
        if command == RESUME && f.cancel.is_none() {
            if let Some(batch) = f.drops.current.clone()
                && matches!(batch.target, Target::Directory(..))
            {
                self.start_drop(batch)
            }
            return;
        }
        if f.cancel.is_some() && !f.loading {
            w.progress(&f.transfer);
        }
    }
}

impl Worker {
    pub(super) fn transfer_drop(&self, batch: Batch) -> io::Result<Reply> {
        self.check()?;
        if batch.generation != self.generation
            || self.session.desktop_generation()? != batch.desktop
            || batch.computer.trim().is_empty()
            || !display_safe(&batch.computer)
        {
            return Err(invalid());
        }
        let (destination, position) = match batch.target {
            Target::Directory(path, position) => (path, position),
            Target::Picture(x, y) => self.session.file_drop_target(x, y)?,
        };
        let target = directory_path("", &destination)?;
        if !display_safe(&target) || target.encode_utf16().count() > 259 {
            return Err(invalid());
        }
        self.check()?;
        self.send(Ok(Reply::DropResolved(target.clone(), position.clone())));
        // No listing, file bytes or upload request until this exact destination
        // has been shown. A negative answer is the default.
        let mut message = format!(
            "{}\n{}\n\n{}",
            batch.computer,
            self.language.text("UploadingTo").replace("{0}", &target),
            self.language
                .text("ItemCount")
                .replace("{0}", &batch.files.len().to_string())
        );
        for path in batch.files.iter().take(8) {
            message.push('\n');
            message.push_str(text(path)?);
        }
        if batch.files.len() > 8 {
            message.push_str("\n…");
        }
        self.check()?;
        let response = unsafe {
            MessageBoxW(
                self.hwnd as HWND,
                wide(&message).as_ptr(),
                wide(self.language.text("UploadDestination")).as_ptr(),
                MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONQUESTION,
            )
        };
        if response != IDOK {
            return Ok(Reply::Dismissed);
        }
        self.check()?;
        for path in batch.files.iter() {
            let s = text(path)?;
            // Reject UNC, devices, mapped network drives and junctions.
            if !source_name(s)
                || !matches!(
                    unsafe { GetDriveTypeW(wide(&s[..3]).as_ptr()) },
                    2 | 3 | 5 | 6
                )
            {
                return Err(invalid());
            }
            if local_item(path)?.is_none() {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        self.check()?;
        self.upload(batch.files.to_vec(), &target, true)?;
        let warning = position.and_then(|p| p.position(&self.session, &batch.files).err());
        Ok(Reply::Uploaded(warning))
    }
}

// The queue is an owned window, separate from the viewer. The normal App
// tick takes button actions, so these messages cannot re-enter a borrowed App.
const STOP: isize = 101;
const RESUME: isize = 102;
const CLOSE: isize = 103;
const LIST: i32 = 104;
const BAR: i32 = 105;
const STATUS: i32 = 106;
const DARK: isize = 1 << 16;

struct TransferWindow {
    hwnd: HWND,
    font: HFONT,
    language: Language,
    last: String,
    preparing: bool,
}

fn arrange(hwnd: HWND) {
    unsafe {
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r);
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let s = |d: i32| (d * dpi + 48) / 96;
        let w = (r.right - s(32)).max(1);
        let list = (r.bottom - s(144)).max(1);
        for (id, x, y, width, height) in [
            (LIST, s(16), s(16), w, list),
            (BAR, s(16), s(16) + list, w, s(12)),
            (STATUS, s(16), s(36) + list, w, s(52)),
            (STOP as i32, s(19), s(91) + list, s(96), s(31)),
            (RESUME as i32, s(121), s(91) + list, s(225), s(31)),
        ] {
            let item = GetDlgItem(hwnd, id);
            if !item.is_null() {
                MoveWindow(item, x, y, width, height, 1);
            }
        }
        let items = GetDlgItem(hwnd, LIST);
        if !items.is_null() {
            SendMessageW(
                items,
                LVM_SETCOLUMNWIDTH,
                0,
                (w - s(223)).max(s(150)) as isize,
            );
            SendMessageW(items, LVM_SETCOLUMNWIDTH, 1, s(180) as isize);
        }
    }
}

// The workspace has a normal GetMessage loop rather than a dialog manager.
// Route Tab within these standard controls and leave list navigation to Windows.
unsafe extern "system" fn child_proc(
    hwnd: HWND,
    msg: u32,
    wp: usize,
    lp: isize,
    id: usize,
    _: usize,
) -> isize {
    unsafe {
        if msg == WM_KEYDOWN {
            let parent = GetParent(hwnd);
            match wp as u16 {
                VK_TAB => {
                    let next = GetNextDlgTabItem(parent, hwnd, down(VK_SHIFT) as i32);
                    if !next.is_null() {
                        SetFocus(next);
                    }
                    return 0;
                }
                VK_RETURN if matches!(id as isize, STOP | RESUME) => {
                    SendMessageW(hwnd, BM_CLICK, 0, 0);
                    return 0;
                }
                VK_ESCAPE => {
                    SendMessageW(parent, WM_CLOSE, 0, 0);
                    return 0;
                }
                _ => (),
            }
        } else if msg == WM_CHAR && matches!(wp as u16, VK_TAB | VK_RETURN | VK_ESCAPE) {
            return 0;
        } else if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(child_proc), id);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

unsafe extern "system" fn transfer_proc(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    unsafe {
        match msg {
            WM_GETMINMAXINFO => {
                let info = &mut *(lp as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                info.ptMinTrackSize = POINT {
                    x: 510 * dpi / 96,
                    y: 300 * dpi / 96,
                };
                0
            }
            WM_DPICHANGED => {
                let r = &*(lp as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                0
            }
            WM_SIZE => {
                arrange(hwnd);
                0
            }
            WM_SETFOCUS => {
                let list = GetDlgItem(hwnd, LIST);
                if !list.is_null() {
                    SetFocus(list);
                }
                0
            }
            WM_CTLCOLORSTATIC | WM_ERASEBKGND => {
                let dc = wp as HDC;
                let dark = GetWindowLongPtrW(hwnd, GWLP_USERDATA) & DARK != 0;
                let p = Palette::new(dark);
                let brush = GetStockObject(DC_BRUSH);
                SetDCBrushColor(dc, rgb(p.canvas));
                if msg == WM_CTLCOLORSTATIC {
                    SetTextColor(dc, rgb(p.text));
                    SetBkColor(dc, rgb(p.canvas));
                    brush as isize
                } else {
                    let mut r = RECT::default();
                    GetClientRect(hwnd, &mut r);
                    FillRect(dc, &r, brush);
                    1
                }
            }
            WM_COMMAND if (wp >> 16) != BN_CLICKED as usize => 0,
            WM_COMMAND | WM_CLOSE => {
                let id = if msg == WM_CLOSE {
                    CLOSE
                } else {
                    (wp & 0xffff) as isize
                };
                if matches!(id, STOP | RESUME | CLOSE) {
                    let current = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                    if current & !DARK != CLOSE {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (current & DARK) | id);
                    }
                    if id == CLOSE {
                        ShowWindow(hwnd, SW_HIDE);
                    }
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

impl TransferWindow {
    fn new(owner: HWND, language: Language, dark: bool) -> io::Result<Self> {
        unsafe {
            let init = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES | ICC_PROGRESS_CLASS,
            };
            if InitCommonControlsEx(&init) == 0 {
                return Err(io::Error::last_os_error());
            }
            let instance = GetModuleHandleW(null());
            let class = w!("RemoteDebugger.Native.Transfers");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(transfer_proc),
                hInstance: instance,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hIcon: LoadIconW(instance, 1usize as _),
                lpszClassName: class,
                ..Default::default()
            });
            let dpi = GetDpiForWindow(owner).max(96);
            let mut size = Rect(0, 0, 620, 340).scaled(dpi);
            let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
            windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut size, style, 0, 0, dpi);
            let (w, h) = (size.right - size.left, size.bottom - size.top);
            let mut r = RECT::default();
            GetWindowRect(owner, &mut r);
            let hwnd = CreateWindowExW(
                0,
                class,
                wide(language.text("FileTransfers")).as_ptr(),
                style,
                (r.left + r.right - w) / 2,
                (r.top + r.bottom - h) / 2,
                w,
                h,
                owner,
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return Err(io::Error::last_os_error());
            }
            let font = CreateFontW(
                -((dpi as i32 * 10 + 36) / 72),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                DEFAULT_QUALITY as u32,
                0,
                w!("Segoe UI"),
            );
            let window = Self {
                hwnd,
                font,
                language,
                last: String::new(),
                preparing: true,
            };
            crate::window::titlebar(hwnd, dark);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, if dark { DARK } else { 0 });
            for (id, class, caption, flags) in [
                (
                    LIST,
                    WC_LISTVIEWW,
                    "",
                    WS_TABSTOP | LVS_REPORT | LVS_SHOWSELALWAYS | WS_BORDER,
                ),
                (BAR, PROGRESS_CLASSW, "", PBS_SMOOTH | PBS_MARQUEE),
                (
                    STATUS,
                    w!("STATIC"),
                    language.text("PreparingFileTransfer"),
                    0x80, // SS_NOPREFIX. Display literal ampersands in status messages.
                ),
                (
                    STOP as i32,
                    w!("BUTTON"),
                    language.text("Cancel"),
                    WS_TABSTOP,
                ),
                (
                    RESUME as i32,
                    w!("BUTTON"),
                    language.text("ResumeTransfers"),
                    WS_TABSTOP | WS_DISABLED,
                ),
            ] {
                let item = CreateWindowExW(
                    0,
                    class,
                    wide(caption).as_ptr(),
                    WS_CHILD | WS_VISIBLE | flags,
                    0,
                    0,
                    1,
                    1,
                    hwnd,
                    id as HMENU,
                    instance,
                    null(),
                );
                if item.is_null() {
                    return Err(io::Error::last_os_error());
                }
                if flags & WS_TABSTOP != 0
                    && SetWindowSubclass(item, Some(child_proc), id as usize, 0) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                SendMessageW(item, WM_SETFONT, font as usize, 0);
            }
            SendMessageW(GetDlgItem(hwnd, BAR), PBM_SETMARQUEE, 1, 0);
            let items = GetDlgItem(hwnd, LIST);
            let p = Palette::new(dark);
            SendMessageW(
                items,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
            );
            SendMessageW(items, LVM_SETBKCOLOR, 0, rgb(p.surface) as isize);
            SendMessageW(items, LVM_SETTEXTBKCOLOR, 0, rgb(p.surface) as isize);
            SendMessageW(items, LVM_SETTEXTCOLOR, 0, rgb(p.text) as isize);
            for (i, key) in ["Name", "State"].into_iter().enumerate() {
                let mut title = wide(language.text(key));
                let col = LVCOLUMNW {
                    mask: LVCF_WIDTH | LVCF_TEXT,
                    cx: 100,
                    pszText: title.as_mut_ptr(),
                    ..Default::default()
                };
                SendMessageW(items, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
            }
            arrange(hwnd);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Ok(window)
        }
    }
    fn take_command(&self) -> isize {
        unsafe {
            let state = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA);
            if state & !DARK != 0 {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, state & DARK);
            }
            state & !DARK
        }
    }
    fn list(&self, names: &[String]) {
        unsafe {
            let list = GetDlgItem(self.hwnd, LIST);
            SendMessageW(list, WM_SETREDRAW, 0, 0);
            SendMessageW(list, LVM_DELETEALLITEMS, 0, 0);
            for (i, name) in names.iter().enumerate() {
                let mut text = wide(name);
                let row = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: i as i32,
                    pszText: text.as_mut_ptr(),
                    ..Default::default()
                };
                SendMessageW(list, LVM_INSERTITEMW, 0, &row as *const _ as isize);
                self.state(i, "Waiting");
            }
            SendMessageW(list, WM_SETREDRAW, 1, 0);
            InvalidateRect(list, null(), 1);
        }
    }
    fn state(&self, i: usize, key: &'static str) {
        unsafe {
            let list = GetDlgItem(self.hwnd, LIST);
            let mut text = wide(self.language.text(key));
            let row = LVITEMW {
                iSubItem: 1,
                pszText: text.as_mut_ptr(),
                ..Default::default()
            };
            SendMessageW(list, LVM_SETITEMTEXTW, i, &row as *const _ as isize);
            if key == "Running" {
                SendMessageW(list, LVM_ENSUREVISIBLE, i, 0);
            }
        }
    }
    fn stop_marquee(&mut self) {
        if self.preparing {
            self.preparing = false;
            unsafe {
                let bar = GetDlgItem(self.hwnd, BAR);
                SendMessageW(bar, PBM_SETMARQUEE, 0, 0);
                SetWindowLongPtrW(
                    bar,
                    GWL_STYLE,
                    GetWindowLongPtrW(bar, GWL_STYLE) & !(PBS_MARQUEE as isize),
                );
            }
        }
    }
    fn queued(&self, count: usize) {
        if count > 0 {
            let waiting = self
                .language
                .text("TransferQueueWaiting")
                .replace("{0}", &count.to_string());
            let title = format!("{} — {waiting}", self.language.text("FileTransfers"));
            unsafe {
                SetWindowTextW(self.hwnd, wide(&title).as_ptr());
            }
        }
    }
    fn progress(&mut self, t: &Transfer) {
        if t.meter.is_some() {
            self.stop_marquee();
        }
        let details = t.details(self.language);
        if self.last == details {
            return;
        }
        self.last = details;
        let percent = if t.total == 0 {
            0
        } else {
            (t.done as u128 * 100 / t.total as u128).min(100) as usize
        };
        unsafe {
            SetWindowTextW(GetDlgItem(self.hwnd, STATUS), wide(&self.last).as_ptr());
            SendMessageW(GetDlgItem(self.hwnd, BAR), PBM_SETPOS, percent, 0);
        }
    }
    fn pause(&mut self, detail: &str, resolved: bool) {
        self.stop_marquee();
        unsafe {
            SetWindowTextW(GetDlgItem(self.hwnd, STATUS), wide(detail).as_ptr());
            let resume = GetDlgItem(self.hwnd, RESUME as i32);
            EnableWindow(resume, resolved as i32);
            if GetFocus() == GetDlgItem(self.hwnd, STOP as i32) {
                SetFocus(if resolved {
                    resume
                } else {
                    GetDlgItem(self.hwnd, LIST)
                });
            }
            EnableWindow(GetDlgItem(self.hwnd, STOP as i32), 0);
        }
    }
}
impl Drop for TransferWindow {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(self.hwnd) != 0 {
                DestroyWindow(self.hwnd);
            }
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_local_drop_paths() {
        assert!(source_name(r"C:\Users\Anna\musée\photo.png"));
        for bad in [
            r"C:\",
            r"\\server\share\a",
            r"\\?\C:\file",
            r"C:\public\..\secret",
            r"C:\nul.txt",
            r"D:\test:ads",
            "D:\\file\u{202e}txt.exe",
            r"E:\a\.\b",
        ] {
            assert!(!source_name(bad), "{bad}");
        }
        assert!(!source_name(&format!(r"F:\{}", "t".repeat(257))));
    }
    #[test]
    fn paused_batch_keeps_its_confirmed_target_ahead_of_later_drops() {
        let batch = |x| Batch {
            generation: 1,
            desktop: 2,
            computer: "receiver".into(),
            files: Arc::from([PathBuf::from(format!(r"C:\file{x}"))]),
            target: Target::Picture(x, 60),
        };
        let mut drops = Drops {
            current: Some(batch(1)),
            waiting: VecDeque::from([batch(2), batch(3)]),
            ..Default::default()
        };
        drops.resolved(r"C:\Desktop".into(), None);
        assert!(drops.next_batch().is_none());
        assert!(
            matches!(&drops.current.as_ref().unwrap().target, Target::Directory(path, _) if path == r"C:\Desktop")
        );
        drops.placement_warning("verified");
        assert!(matches!(
            drops.next_batch().unwrap().target,
            Target::Picture(2, 60)
        ));
        assert!(matches!(
            drops.next_batch().unwrap().target,
            Target::Picture(3, 60)
        ));
        assert!(!drops.busy());
    }
    #[test]
    fn a_placement_warning_never_leaves_a_verified_upload_for_resume() {
        let mut drops = Drops {
            current: Some(Batch {
                generation: 1,
                desktop: 2,
                computer: "receiver".into(),
                files: Arc::from([PathBuf::from(r"C:\file")]),
                target: Target::Picture(30, 60),
            }),
            ..Default::default()
        };
        drops.resolved(r"C:\Desktop".into(), None);
        assert!(drops.busy());
        drops.placement_warning("verified");
        assert!(drops.current.is_none() && !drops.busy());
    }
    #[test]
    fn only_a_visible_owned_signed_in_windows_desktop_can_accept_drops() {
        let allowed = DropGate {
            connected: true,
            desktop: 2,
            authorized: Some(2),
            ..DropGate::default()
        };
        assert!(allowed.allows());
        for denied in [
            DropGate {
                view_only: true,
                ..allowed
            },
            DropGate {
                phone: true,
                ..allowed
            },
            DropGate {
                hidden: true,
                ..allowed
            },
            DropGate {
                connected: false,
                ..allowed
            },
            DropGate {
                authorized: None,
                ..allowed
            },
            DropGate {
                authorized: Some(3),
                ..allowed
            },
            DropGate {
                desktop: -1,
                authorized: Some(-1),
                ..allowed
            },
        ] {
            assert!(!denied.allows())
        }
    }
    #[test]
    fn scrolled_list_uses_visible_folder_and_forgets_drag_state_on_desktop_change() {
        let mut f = Files::default();
        f.directory = r"C:\Files".into();
        f.edit.set(f.directory.clone());
        f.loaded = true;
        f.grid = Rect(30, 40, 400, 200);
        f.first = 1;
        f.capacity = 3;
        f.rows = listing(
            &f.directory,
            &json!([
                {"name":"a","path":r"C:\Files\a","directory":false},
                {"name":"b","path":r"C:\Files\b","directory":true},
                {"name":"c","path":r"C:\Files\c","directory":false}
            ]),
        )
        .unwrap();
        assert_eq!(
            f.drop_directory(31, 40 + HEADER).as_deref(),
            Some(r"C:\Files\b")
        );
        assert_eq!(
            f.drop_directory(31, 40 + HEADER + ROW).as_deref(),
            Some(r"C:\Files")
        );
        assert_eq!(
            f.drop_directory(31, 40 + HEADER + 2 * ROW).as_deref(),
            Some(r"C:\Files")
        );
        assert!(f.drop_directory(29, 40 + HEADER).is_none());
        assert!(f.drop_directory(31, 40).is_none());
        let cancel = Arc::new(AtomicBool::new(false));
        f.cancel = Some(cancel.clone());
        f.drops.current = Some(Batch {
            generation: 10,
            desktop: 2,
            computer: "receiver".into(),
            files: Arc::from([]),
            target: Target::Picture(30, 60),
        });
        assert!(!f.ready());
        assert_eq!(
            f.drop_directory(31, 40 + HEADER).as_deref(),
            Some(r"C:\Files\b")
        );
        f.reset();
        assert!(!f.drops.busy() && cancel.load(AtomicOrder::Acquire) && !f.ready());
    }
}
