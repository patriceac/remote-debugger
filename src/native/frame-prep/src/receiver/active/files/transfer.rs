use super::{Current, DENIED, Files, INVALID, check, paths, reply, text, wire};
use base64::{Engine, engine::general_purpose::STANDARD};
use rd_controller::file_transfer as bulk;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{self, SeekFrom},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    sync::Mutex as AsyncMutex,
};
use windows_sys::Win32::Storage::FileSystem::*;
use zeroize::Zeroizing;

pub(super) struct Stream<'a, S> {
    pub socket: &'a mut S,
    pub id: &'a str,
    pub raw: &'a mut bool,
    pub current: Current<'a>,
}

// A changed grant also stops a stream when the peer is continuously ready.
impl<S: AsyncRead + Unpin> AsyncRead for Stream<'_, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        check(self.current)?;
        Pin::new(&mut *self.socket).poll_read(cx, buf)
    }
}
impl<S: AsyncWrite + Unpin> AsyncWrite for Stream<'_, S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        check(self.current)?;
        Pin::new(&mut *self.socket).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        check(self.current)?;
        Pin::new(&mut *self.socket).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.socket).poll_shutdown(cx)
    }
}
impl<S: AsyncWrite + Unpin> Stream<'_, S> {
    async fn ready(&mut self, data: Value) -> io::Result<()> {
        *self.raw = true;
        tokio::time::timeout(bulk::IDLE, wire::send(self, &reply(self.id, data)))
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
    }
}

#[derive(PartialEq)]
struct Proposal {
    path: PathBuf,
    size: u64,
    hash: String,
    overwrite: bool,
}

pub(super) struct Upload {
    spec: Proposal,
    file: File,
}
pub(super) type Uploads = Mutex<HashMap<String, Arc<AsyncMutex<Upload>>>>;

fn offset(args: &Value) -> io::Result<u64> {
    args.get("offset")
        .map_or(Ok(0), |n| n.as_u64().ok_or_else(|| INVALID.into()))
}

async fn digest(file: &mut File, current: Current<'_>) -> io::Result<String> {
    file.rewind().await?;
    let mut hash = Sha256::new();
    let mut bytes = Zeroizing::new(vec![0; bulk::CHUNK]);
    loop {
        check(current)?;
        let n = file.read(&mut bytes).await?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Ok(format!("{:X}", hash.finalize()))
}

fn info(path: &Path, size: u64, hash: &str) -> Value {
    let version = rd_update_job::file_version(path)
        .ok()
        .map(|[a, b, c, d]| format!("{a}.{b}.{c}.{d}"));
    json!({"path":path,"size":size,"sha256":hash,"fileVersion":version})
}

impl Files {
    async fn read<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        op: &str,
        args: &Value,
        stream: &mut Stream<'_, S>,
    ) -> io::Result<Value> {
        let path = self.locations.resolve(text(args, "path")?, false)?;
        let _held = paths::pin(path.parent().ok_or(INVALID)?, false, stream.current)?;
        let source = paths::open(&path, true)?;
        let meta = source.metadata()?;
        if !meta.is_file() {
            return Err(INVALID.into());
        }
        let size = meta.len();
        bulk::check(0, size)?;
        let mut file = File::from_std(source);
        if op == "file.read" {
            let at = offset(args)?;
            bulk::check(at, size)?;
            file.seek(SeekFrom::Start(at)).await?;
            let mut data = Zeroizing::new(vec![0; (size - at).min(bulk::CHUNK as u64) as usize]);
            file.read_exact(&mut data).await?;
            return Ok(json!({"offset":at,"data":STANDARD.encode(&*data)}));
        }
        let hash = digest(&mut file, stream.current).await?;
        if op == "file.info" {
            return Ok(info(&path, size, &hash));
        }
        let requested = offset(args)?;
        let at = if requested <= size
            && args["sha256"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&hash))
        {
            requested
        } else {
            0
        };
        file.seek(SeekFrom::Start(at)).await?;
        stream
            .ready(json!({"offset":at,"size":size,"sha256":hash}))
            .await?;
        bulk::send(&mut file, stream, at, size, &mut |_| {}).await?;
        *stream.raw = false;
        Ok(json!({"verified":true,"sha256":hash}))
    }

    fn reserve(
        &self,
        id: &str,
        args: &Value,
        current: Current<'_>,
    ) -> io::Result<Arc<AsyncMutex<Upload>>> {
        let hash = text(args, "sha256")?.to_ascii_uppercase();
        if !rd_update_job::digest_id(&hash) {
            return Err(INVALID.into());
        }
        let size = args["size"].as_u64().ok_or(INVALID)?;
        bulk::check(0, size)?;
        let path = self.locations.resolve(text(args, "path")?, false)?;
        let overwrite = args
            .get("overwrite")
            .map(Value::as_bool)
            .unwrap_or(Some(true))
            .ok_or(INVALID)?;
        let spec = Proposal {
            path,
            size,
            hash,
            overwrite,
        };
        let mut uploads = self.uploads.lock().map_err(|_| DENIED)?;
        if let Some(old) = uploads.get(id) {
            if old.try_lock().map_err(|_| DENIED)?.spec != spec {
                return Err(DENIED.into());
            }
            return Ok(old.clone());
        }
        if uploads.len() >= 32 || (paths::preflight(&spec.path, false, current)? && !overwrite) {
            return Err(DENIED.into());
        }
        let _held = paths::pin(&self.locations.scratch, true, current)?;
        check(current)?;
        let file = File::from_std(tempfile::tempfile_in(&self.locations.scratch)?);
        let upload = Arc::new(AsyncMutex::new(Upload { spec, file }));
        uploads.insert(id.into(), upload.clone());
        Ok(upload)
    }

    pub(super) async fn transfer<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        op: &str,
        args: &Value,
        stream: &mut Stream<'_, S>,
    ) -> io::Result<Value> {
        if matches!(op, "file.download" | "file.info" | "file.read") {
            return self.read(op, args, stream).await;
        }
        let id = text(args, "transfer")?;
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(INVALID.into());
        }
        let upload = if op == "upload.begin" {
            self.reserve(id, args, stream.current)?
        } else {
            let uploads = self.uploads.lock().map_err(|_| DENIED)?;
            match uploads.get(id) {
                Some(active) => active.clone(),
                None if op == "upload.abort" => return Ok(json!({"aborted":true,"transfer":id})),
                None => return Err(INVALID.into()),
            }
        };
        let mut upload_guard = upload.try_lock().map_err(|_| DENIED)?;
        if !self
            .uploads
            .lock()
            .map_err(|_| DENIED)?
            .get(id)
            .is_some_and(|slot| Arc::ptr_eq(slot, &upload))
        {
            return Err(DENIED.into());
        }
        let upload = &mut *upload_guard;
        let discard = || -> io::Result<()> {
            self.uploads.lock().map_err(|_| DENIED)?.remove(id);
            Ok(())
        };
        if op == "upload.abort" {
            discard()?;
            return Ok(json!({"aborted":true,"transfer":id}));
        }
        let size = upload.spec.size;
        // A cancelled async write may still be completing on the blocking pool.
        let at = upload.file.seek(SeekFrom::End(0)).await?;
        bulk::check(at, size)?;
        match op {
            "upload.begin" | "upload.status" => {
                return Ok(json!({"transfer":id,"offset":at,"size":size}));
            }
            "upload.chunk" => return upload.chunk(args, at, stream.current).await,
            "file.upload" => {
                stream.ready(json!({"offset":at,"size":size})).await?;
                bulk::receive(stream, &mut upload.file, at, size, &mut |_| {}).await?;
                *stream.raw = false;
            }
            "upload.commit" if at == size => (),
            _ => return Err(INVALID.into()),
        }
        let hash = digest(&mut upload.file, stream.current).await?;
        if hash != upload.spec.hash {
            discard()?;
            return Err(INVALID.into());
        }
        let path = upload.spec.path.clone();
        let parent = path.parent().ok_or(INVALID)?;
        let _held = paths::pin(parent, true, stream.current)?;
        let mut staged = Staged::new(parent)?;
        upload.file.rewind().await?;
        let mut output = File::from_std(staged.file.try_clone()?);
        let mut buffer = Zeroizing::new(vec![0; bulk::CHUNK]);
        let mut remaining = size;
        while remaining != 0 {
            check(stream.current)?;
            let n = remaining.min(bulk::CHUNK as u64) as usize;
            upload.file.read_exact(&mut buffer[..n]).await?;
            output.write_all(&buffer[..n]).await?;
            remaining -= n as u64;
        }
        output.flush().await?;
        output.sync_all().await?;
        drop(output);
        if paths::preflight(&path, false, stream.current)? && !upload.spec.overwrite {
            return Err(DENIED.into());
        }
        check(stream.current)?;
        staged.publish(&path, upload.spec.overwrite)?;
        drop(staged);
        discard()?;
        let _source = paths::open(&path, true)?;
        Ok(info(&path, size, &hash))
    }
}

impl Upload {
    async fn chunk(&mut self, args: &Value, at: u64, current: Current<'_>) -> io::Result<Value> {
        let encoded = text(args, "data")?;
        if encoded.len() > bulk::CHUNK.div_ceil(3) * 4 {
            return Err(INVALID.into());
        }
        let data = Zeroizing::new(STANDARD.decode(encoded).map_err(|_| INVALID)?);
        let start = offset(args)?;
        let end = start.checked_add(data.len() as u64).ok_or(INVALID)?;
        if data.len() > bulk::CHUNK || end > self.spec.size || (start != at && end > at) {
            return Err(INVALID.into());
        }
        check(current)?;
        self.file.seek(SeekFrom::Start(start)).await?;
        if start == at {
            self.file.write_all(&data).await?;
            self.file.flush().await?;
        } else {
            let mut old = Zeroizing::new(vec![0; data.len()]);
            self.file.read_exact(&mut old).await?;
            if data != old {
                return Err(INVALID.into());
            }
        }
        Ok(json!({"offset":at.max(end)}))
    }
}

// Publish the exact exclusive file we wrote. A path-based rename would have
// to release the write lock and then trust the source name a second time.
struct Staged {
    file: fs::File,
    published: bool,
}
impl Staged {
    fn new(parent: &Path) -> io::Result<Self> {
        let mut temp = tempfile::Builder::new()
            .prefix(".rd-upload-")
            .make_in(parent, |path| {
                fs::File::options()
                    .write(true)
                    .create_new(true)
                    .access_mode(FILE_GENERIC_WRITE | DELETE)
                    .share_mode(0)
                    .open(path)
            })?;
        temp.disable_cleanup(true);
        Ok(Self {
            file: temp.into_parts().0,
            published: false,
        })
    }

    fn publish(&mut self, path: &Path, overwrite: bool) -> io::Result<()> {
        let name: Vec<_> = path.as_os_str().encode_wide().collect();
        let bytes = name.len() * 2;
        let size = size_of::<FILE_RENAME_INFO>() + bytes;
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let rename = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        // SAFETY: word-aligned, zeroed storage covers the header, UTF-16
        // flexible array and trailing NUL. The destination parent stays pinned.
        unsafe {
            (*rename).Anonymous.ReplaceIfExists = overwrite;
            (*rename).FileNameLength = bytes as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                std::ptr::addr_of_mut!((*rename).FileName).cast(),
                name.len(),
            );
            if SetFileInformationByHandle(
                self.file.as_raw_handle(),
                FileRenameInfo,
                rename.cast(),
                size as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        self.published = true;
        Ok(())
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        if !self.published {
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: this live handle has DELETE access, and info is valid.
            unsafe {
                SetFileInformationByHandle(
                    self.file.as_raw_handle(),
                    FileDispositionInfo,
                    (&raw const info).cast(),
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                );
            }
        }
    }
}
