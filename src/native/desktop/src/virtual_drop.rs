//! Explorer virtual files. OLE and its synchronous GetData calls live on the
//! existing file worker's STA. The workspace still processes session changes,
//! progress, cancellation and paints while Explorer requests individual files.
use super::*;
use rd_controller::{InputEvent, InputTarget};
use std::{
    cell::{Cell, RefCell},
    mem::ManuallyDrop,
    ptr::null_mut,
    rc::Rc,
    sync::mpsc,
};
use windows::{
    Win32::{
        Foundation::{
            DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
            DV_E_DVASPECT, DV_E_FORMATETC, E_ABORT, E_FAIL, E_NOTIMPL, E_OUTOFMEMORY, HGLOBAL,
            OLE_E_ADVISENOTSUPPORTED, S_OK,
        },
        System::{
            Com::{
                DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject,
                IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGM_SHARE_DENY_WRITE, STGMEDIUM,
                STGMEDIUM_0, TYMED_HGLOBAL, TYMED_ISTREAM,
            },
            Ole::{
                DROPEFFECT, DROPEFFECT_COPY, DoDragDrop, IDropSource, IDropSource_Impl,
                OleInitialize, OleUninitialize, ReleaseStgMedium,
            },
            SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::Shell::{
            IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
            SHCreateStreamOnFileEx,
        },
    },
    core::{BOOL, HRESULT, PCWSTR, Ref, Result as ComResult, implement},
};
use windows_sys::Win32::{
    Foundation::GlobalFree,
    System::{
        DataExchange::RegisterClipboardFormatW,
        Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
};

pub(super) enum Selection {
    Rows(Vec<Entry>),
    Viewer(i32, i32, mpsc::Receiver<()>, InputTarget),
}

fn interrupted() -> io::Error {
    io::ErrorKind::Interrupted.into()
}

impl Worker {
    fn viewer_items(
        &self,
        x: i32,
        y: i32,
        press: mpsc::Receiver<()>,
        target: InputTarget,
    ) -> io::Result<Vec<Item>> {
        press
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| interrupted())?;
        self.check()?;
        let Ok(paths) = self.session.file_selection(&target, x, y) else {
            return Ok(vec![]);
        };
        if paths.is_empty() {
            return Ok(vec![]);
        }
        self.check()?;
        // Never issue a remote mouse-up over an in-progress Explorer drag.
        let escape = |down| InputEvent::Key {
            virtual_key: VK_ESCAPE,
            down,
            extended: false,
        };
        self.session
            .send_inputs(&target, &[escape(true), escape(false)])?;
        let mut items = Vec::new();
        for group in paths.chunks(256) {
            self.check()?;
            let reply = self.session.file_manifest(group)?;
            let chunk = reply.as_array().ok_or_else(invalid)?;
            if items.len() + chunk.len() > LIMIT {
                return Err(invalid());
            }
            // Explorer returns paths only. Recover each root's type from its
            // own manifest entry, then apply the file list's subtree checks.
            let rows = group
                .iter()
                .map(|path| {
                    let name = Path::new(path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(invalid)?;
                    let root = chunk
                        .iter()
                        .find(|item| {
                            item["sourcePath"]
                                .as_str()
                                .is_some_and(|s| s.eq_ignore_ascii_case(path))
                        })
                        .ok_or_else(invalid)?;
                    Ok(Entry {
                        name: name.into(),
                        path: path.clone(),
                        folder: root["directory"].as_bool().ok_or_else(invalid)?,
                        size: None,
                        date: None,
                        index: 0,
                    })
                })
                .collect::<io::Result<Vec<_>>>()?;
            items.extend(approved_paths(&rows, chunk)?);
        }
        Ok(items)
    }

    pub(super) fn export(&self, selection: Selection, cache: PathBuf) -> io::Result<Reply> {
        let items = match selection {
            Selection::Rows(rows) => self.manifest(&rows)?,
            Selection::Viewer(x, y, press, target) => self.viewer_items(x, y, press, target)?,
        };
        if items.is_empty() {
            return Ok(Reply::Dismissed);
        }
        self.check()?;
        let descriptors = descriptor_group(&items)?;
        let names: Vec<_> = items
            .iter()
            .filter(|v| !v.directory)
            .map(|v| v.relative_path.clone())
            .collect();
        let files = names.len();
        let (ack, ready) = mpsc::channel();
        self.send(Ok(Reply::DragReady(names, ack)));
        ready
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| interrupted())?;
        self.check()?;
        if unsafe { GetAsyncKeyState(VK_LBUTTON.into()) } >= 0 {
            return Err(interrupted());
        }
        unsafe { OleInitialize(None) }.map_err(io::Error::other)?;
        struct Ole;
        impl Drop for Ole {
            fn drop(&mut self) {
                unsafe { OleUninitialize() }
            }
        }
        let _ole = Ole;
        let progress = Rc::new(Progress {
            asynchronous: Cell::new(true),
            ..Progress::default()
        });
        let formats = formats()?;
        let total = items.iter().map(|v| v.size).sum();
        let data: IDataObject = Source {
            worker: self.clone(),
            progress: progress.clone(),
            cache,
            items,
            total,
            descriptors,
            formats,
        }
        .into();
        let source: IDropSource = Drag(self.cancel.clone()).into();
        let mut effect = DROPEFFECT::default();
        let result = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
        result.ok().map_err(io::Error::other)?;
        if result != DRAGDROP_S_DROP {
            return Err(interrupted());
        }
        // Explorer can post GetData to this apartment *after* DoDragDrop
        // returns. Keep pumping until EndOperation or local cancellation.
        while progress.started.get() && progress.end.get().is_none() {
            self.check()?;
            unsafe {
                MsgWaitForMultipleObjectsEx(0, null(), 100, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_QUIT {
                        return Err(interrupted());
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        self.check()?;
        if let Some(error) = progress.failure.take() {
            return Err(error);
        }
        if let Some((hr, finished)) = progress.end.get() {
            hr.ok().map_err(io::Error::other)?;
            effect = DROPEFFECT(finished);
        }
        if effect.0 & DROPEFFECT_COPY.0 == 0 {
            return Err(interrupted());
        }
        Ok(Reply::DragEnd(
            (0..files)
                .filter(|row| !progress.requested.borrow().contains(row))
                .collect(),
        ))
    }
}

fn descriptor_group(items: &[Item]) -> io::Result<Vec<u8>> {
    if !(1..=LIMIT).contains(&items.len()) {
        return Err(invalid());
    }
    let mut names = HashSet::new();
    let mut bytes = Vec::with_capacity(4 + 592 * items.len());
    bytes.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for item in items {
        if !names.insert(item.relative_path.replace('/', "\\").to_uppercase()) {
            return Err(invalid());
        }
        let date =
            OffsetDateTime::parse(item.modified_utc.as_deref().ok_or_else(invalid)?, &Rfc3339)
                .map_err(|_| invalid())?;
        let ticks = date.unix_timestamp_nanos().div_euclid(100) + 116_444_736_000_000_000;
        let modified = u64::try_from(ticks).map_err(|_| invalid())?;
        bytes.extend_from_slice(&rd_controller::transfer_descriptor(
            &item.relative_path,
            item.directory,
            item.size,
            modified,
        )?);
    }
    Ok(bytes)
}

#[implement(IDropSource)]
struct Drag(Arc<AtomicBool>);
impl IDropSource_Impl for Drag_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() || self.0.load(AtomicOrder::Acquire) {
            DRAGDROP_S_CANCEL
        } else if !keys.contains(MK_LBUTTON) {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }
    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[derive(Default)]
struct Progress {
    asynchronous: Cell<bool>,
    started: Cell<bool>,
    end: Cell<Option<(HRESULT, u32)>>,
    failure: RefCell<Option<io::Error>>,
    requested: RefCell<HashSet<usize>>,
    done: Cell<u64>,
}

// COM must marshal Explorer's background requests onto this one STA. The
// progress cells and materialization cache are deliberately apartment-local.
#[implement(IDataObject, IDataObjectAsyncCapability, Agile = false)]
struct Source {
    worker: Worker,
    progress: Rc<Progress>,
    cache: PathBuf,
    items: Vec<Item>,
    total: u64,
    descriptors: Vec<u8>,
    formats: [FORMATETC; 3],
}

impl IDataObjectAsyncCapability_Impl for Source_Impl {
    fn SetAsyncMode(&self, enabled: BOOL) -> ComResult<()> {
        self.progress.asynchronous.set(enabled.as_bool());
        Ok(())
    }
    fn GetAsyncMode(&self) -> ComResult<BOOL> {
        Ok(self.progress.asynchronous.get().into())
    }
    fn StartOperation(&self, _: Ref<IBindCtx>) -> ComResult<()> {
        self.progress.started.set(true);
        Ok(())
    }
    fn InOperation(&self) -> ComResult<BOOL> {
        Ok((self.progress.started.get() && self.progress.end.get().is_none()).into())
    }
    fn EndOperation(&self, result: HRESULT, _: Ref<IBindCtx>, effect: u32) -> ComResult<()> {
        self.progress.end.set(Some((result, effect)));
        Ok(())
    }
}

fn formats() -> io::Result<[FORMATETC; 3]> {
    let register = |name: &str, medium: u32, index| {
        let id = unsafe { RegisterClipboardFormatW(wide(name).as_ptr()) };
        if id == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(FORMATETC {
            cfFormat: id as u16,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: index,
            tymed: medium,
            ..Default::default()
        })
    };
    Ok([
        register("FileGroupDescriptorW", TYMED_HGLOBAL.0 as u32, -1)?,
        register("FileContents", TYMED_ISTREAM.0 as u32, 0)?,
        register("Preferred DropEffect", TYMED_HGLOBAL.0 as u32, -1)?,
    ])
}

fn global(bytes: &[u8]) -> ComResult<STGMEDIUM> {
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1));
        if handle.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        let memory = GlobalLock(handle);
        if memory.is_null() {
            GlobalFree(handle);
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), memory.cast(), bytes.len());
        GlobalUnlock(handle);
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 {
                hGlobal: HGLOBAL(handle),
            },
            ..Default::default()
        })
    }
}

impl Source {
    fn stream(&self, index: usize) -> io::Result<STGMEDIUM> {
        self.worker.check()?;
        let item = &self.items[index];
        let row = self.items[..index].iter().filter(|v| !v.directory).count();
        let path = self
            .cache
            .join(self.worker.session.drag_cache_name(&item.source_path));
        if !self.progress.requested.borrow().contains(&row) {
            match local_item(&self.cache)? {
                Some(true) => (),
                Some(false) => return Err(invalid()),
                None => fs::create_dir(&self.cache)?,
            }
            self.worker.send(Ok(Reply::DropItem(row, false)));
            let done = self.progress.done.get();
            let verified = self.worker.session.download(
                &item.source_path,
                &path,
                true,
                &self.worker.cancel,
                self.worker.progress(&item.relative_path, done, self.total),
            )?;
            if verified.size != item.size {
                let _ = fs::remove_file(&path);
                return Err(invalid());
            }
            self.progress.done.set(done + item.size);
            self.progress.requested.borrow_mut().insert(row);
            self.worker.send(Ok(Reply::DropItem(row, true)));
        }
        self.worker.check()?;
        if local_item(&path)? != Some(false) || fs::metadata(&path)?.len() != item.size {
            return Err(invalid());
        }
        let stream = unsafe {
            SHCreateStreamOnFileEx(
                PCWSTR(wide(text(&path)?).as_ptr()),
                STGM_SHARE_DENY_WRITE.0,
                0,
                false,
                None,
            )
        }
        .map_err(io::Error::other)?;
        Ok(STGMEDIUM {
            tymed: TYMED_ISTREAM.0 as u32,
            u: STGMEDIUM_0 {
                pstm: ManuallyDrop::new(Some(stream)),
            },
            ..Default::default()
        })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // Only delete complete verified copies. The controller's device-bound
        // hash and partial sidecar allow a cancelled drag to resume securely.
        for (row, item) in self.items.iter().filter(|v| !v.directory).enumerate() {
            if self.progress.requested.borrow().contains(&row) {
                let file = self
                    .cache
                    .join(self.worker.session.drag_cache_name(&item.source_path));
                if matches!(local_item(&file), Ok(Some(false))) {
                    let _ = fs::remove_file(file);
                }
            }
        }
    }
}

impl IDataObject_Impl for Source_Impl {
    fn GetData(&self, fmt: *const FORMATETC) -> ComResult<STGMEDIUM> {
        self.QueryGetData(fmt).ok()?;
        if self.worker.check().is_err() {
            return Err(E_ABORT.into());
        }
        let f = unsafe { &*fmt };
        if f.cfFormat == self.formats[0].cfFormat {
            return global(&self.descriptors);
        }
        if f.cfFormat == self.formats[2].cfFormat {
            return global(&DROPEFFECT_COPY.0.to_le_bytes());
        }
        let index = f.lindex as usize;
        if self.items[index].directory {
            return global(&[]);
        }
        self.stream(index).map_err(|error| {
            self.progress.failure.replace(Some(error));
            E_FAIL.into()
        })
    }
    fn QueryGetData(&self, fmt: *const FORMATETC) -> HRESULT {
        let Some(f) = (unsafe { fmt.as_ref() }) else {
            return DV_E_FORMATETC;
        };
        if f.dwAspect != DVASPECT_CONTENT.0 {
            return DV_E_DVASPECT;
        }
        let expected =
            if f.cfFormat == self.formats[0].cfFormat || f.cfFormat == self.formats[2].cfFormat {
                TYMED_HGLOBAL
            } else if f.cfFormat == self.formats[1].cfFormat {
                let Some(item) = self.items.get(f.lindex as usize) else {
                    return DV_E_FORMATETC;
                };
                if item.directory {
                    TYMED_HGLOBAL
                } else {
                    TYMED_ISTREAM
                }
            } else {
                return DV_E_FORMATETC;
            };
        if f.tymed & expected.0 as u32 == 0 {
            DV_E_FORMATETC
        } else {
            S_OK
        }
    }
    fn EnumFormatEtc(&self, direction: u32) -> ComResult<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&self.formats) }
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalFormatEtc(&self, input: *const FORMATETC, output: *mut FORMATETC) -> HRESULT {
        if input.is_null() || output.is_null() {
            return DV_E_FORMATETC;
        }
        unsafe {
            *output = *input;
            (*output).ptd = null_mut();
        }
        DATA_S_SAMEFORMATETC
    }
    fn SetData(
        &self,
        _: *const FORMATETC,
        medium: *const STGMEDIUM,
        release: BOOL,
    ) -> ComResult<()> {
        if release.as_bool() && !medium.is_null() {
            unsafe {
                ReleaseStgMedium(medium.cast_mut());
            }
        }
        Ok(())
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> ComResult<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> ComResult<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> ComResult<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn descriptor_group_rejects_ambiguous_names_and_preserves_windows_time() {
        let file = |name: &str| Item {
            source_path: String::new(),
            relative_path: name.to_owned(),
            directory: false,
            size: 5 << 30,
            modified_utc: Some("1970-01-01T01:00:00+01:00".into()),
        };
        let group = descriptor_group(&[file("hello/été.bin")]).unwrap();
        assert_eq!(group.len(), 596);
        assert_eq!(&group[60..68], &116_444_736_000_000_000u64.to_le_bytes());
        assert_eq!(&group[68..76], &[1, 0, 0, 0, 0, 0, 0, 64]);
        assert!(descriptor_group(&[file("A/b"), file(r"a\B")]).is_err());
        assert!(descriptor_group(&[file(r"..\other")]).is_err());
    }
    #[test]
    fn drag_source_never_requests_a_move_and_cancellation_wins_over_release() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let drag: IDropSource = Drag(cancelled.clone()).into();
        unsafe {
            assert_eq!(drag.QueryContinueDrag(false, MK_LBUTTON), S_OK);
            assert_eq!(
                drag.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)),
                DRAGDROP_S_DROP
            );
            assert_eq!(drag.QueryContinueDrag(true, MK_LBUTTON), DRAGDROP_S_CANCEL);
            cancelled.store(true, AtomicOrder::Release);
            assert_eq!(
                drag.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)),
                DRAGDROP_S_CANCEL
            );
        }
    }
}
