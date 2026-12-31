//! Verified file operations for the current authenticated desktop. The receiver
//! resolves the remote path and runs its normal per-user authorization checks.
pub mod bulk;
use super::{Desktop, Session, State, cancelled};
use crate::{
    denied, digest, enrollment, invalid, is_hex, relay::expired, transport::Channel, wire,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, SeekFrom, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    time::timeout,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_READ, GetFileInformationByHandle,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransferProgress {
    pub transferred: u64,
    pub total: u64,
}

/// Only a viewer drop resolved by Explorer on the live desktop has a position.
#[derive(Clone)]
pub struct DesktopDrop {
    stream: uuid::Uuid,
    directory: String,
    x: i32,
    y: i32,
}

impl DesktopDrop {
    fn request(&self, stream: uuid::Uuid, roots: &[PathBuf]) -> io::Result<Value> {
        if stream != self.stream {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !(1..=256).contains(&roots.len()) {
            return Err(denied());
        }
        let names = roots
            .iter()
            .map(|root| {
                root.file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| valid_transfer_name(n))
                    .ok_or_else(denied)
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(json!({"directory":self.directory,"names":names,"x":self.x,"y":self.y}))
    }

    pub fn position(self, session: &Session, roots: &[PathBuf]) -> io::Result<()> {
        let state = session.state();
        state.require_owner()?;
        if session.file_scope.is_none() {
            return Err(denied());
        }
        let args = self.request(state.viewer.stream_id()?, roots)?;
        let reply = session.file_request("shell.positionDesktop", args, 15)?;
        if reply["positioned"] != true {
            return Err(invalid("Desktop icon placement was not confirmed."));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedTransfer {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

pub fn path_check(value: &str, workspace: bool) -> io::Result<()> {
    if workspace && value.is_empty() {
        return Ok(());
    }
    let bytes = value.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let body = if drive { &value[3..] } else { value };
    if value.trim().is_empty()
        || value.encode_utf16().count() > 32767
        || (!drive && value.starts_with(['/', '\\']))
        || body.split(['/', '\\']).any(|part| {
            let name = part
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase();
            part == ".."
                || part.ends_with(['.', ' '])
                || part
                    .chars()
                    .any(|c| c.is_control() || "<>:\"|?*".contains(c))
                || matches!(
                    name.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                || name
                    .strip_prefix("COM")
                    .or_else(|| name.strip_prefix("LPT"))
                    .is_some_and(|suffix| {
                        suffix.chars().count() == 1 && suffix.chars().any(char::is_numeric)
                    })
        })
        || (!workspace && value.ends_with(['/', '\\']))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use a normal Windows drive path or workspace-relative file path.",
        ));
    }
    Ok(())
}

impl Session {
    fn file_scope(&self) -> io::Result<Desktop> {
        let state = self.state();
        let d = self
            .file_scope
            .as_deref()
            .cloned()
            .unwrap_or_else(|| state.desktop.borrow().clone());
        d.require_tools()?;
        state.current(&d)?;
        if !super::ToolAvailability::from_heartbeat(&state.desktop.borrow().report).files {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(d)
    }

    /// Capture one authenticated desktop before prompting for local paths or
    /// replacements. Every operation in this batch stays bound to that login.
    pub fn bind_files(&self) -> io::Result<Self> {
        self.state().require_owner()?;
        Ok(Self {
            file_scope: Some(std::sync::Arc::new(self.file_scope()?)),
            ..self.clone()
        })
    }

    pub fn desktop_generation(&self) -> io::Result<i64> {
        Ok(self.file_scope()?.generation)
    }

    fn file_request(&self, op: &'static str, data: Value, seconds: u32) -> io::Result<Value> {
        self.runtime.block_on(
            self.state()
                .on_desktop(&self.file_scope()?, op, data, seconds),
        )
    }

    pub fn file_info(&self, path: &str) -> io::Result<Value> {
        path_check(path, false)?;
        self.file_request("file.info", json!({"path":path}), 60)
    }

    pub fn list_files(&self, path: &str) -> io::Result<Value> {
        path_check(path, true)?;
        self.file_request("files", json!({"path":path}), 30)
    }

    /// Resolve a user-initiated Explorer drop only. This lookup neither
    /// reads the selection nor dispatches any transfer or shell changes.
    pub fn file_drop_target(&self, x: i32, y: i32) -> io::Result<(String, Option<DesktopDrop>)> {
        let state = self.state();
        state.require_owner()?;
        if self.file_scope.is_none() {
            return Err(denied());
        }
        let stream = state.viewer.stream_id()?;
        let result = self.file_request("shell.dropTarget", json!({"x":x,"y":y}), 15)?;
        if state.viewer.stream_id()? != stream {
            return Err(io::ErrorKind::Interrupted.into());
        }
        drop_destination(&result, stream, x, y)
    }

    /// Only resolve a viewer drag on the exact desktop and input grant where
    /// the mouse press was acknowledged. A normal window drag has no paths.
    pub fn file_selection(
        &self,
        target: &super::input::InputTarget,
        x: i32,
        y: i32,
    ) -> io::Result<Vec<String>> {
        self.state().require_owner()?;
        if self.file_scope.is_none() || target.is_sign_in() || !self.current_input_view(target) {
            return Err(denied());
        }
        let reply = self.file_request("shell.selection", json!({"x":x, "y":y}), 10)?;
        let paths = reply["paths"].as_array().ok_or_else(denied)?;
        if !self.current_input_view(target) || paths.len() > 10_000 {
            return Err(denied());
        }
        paths
            .iter()
            .map(|value| {
                let path = value.as_str().ok_or_else(denied)?;
                path_check(path, false)?;
                if !Path::new(path).is_absolute() {
                    return Err(denied());
                }
                Ok(path.to_string())
            })
            .collect()
    }

    pub fn drag_cache_name(&self, remote: &str) -> String {
        format!(
            "{}.bin",
            transfer_key(&self.state().route.peer.fingerprint, remote)
        )
    }

    pub fn file_manifest(&self, paths: &[String]) -> io::Result<Value> {
        self.state().require_owner()?;
        if !(1..=256).contains(&paths.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for path in paths {
            path_check(path, false)?;
        }
        let records = self.file_request("files.manifest", json!({"paths":paths}), 30)?;
        validate_entries(
            records
                .as_array()
                .ok_or_else(|| invalid("Invalid transfer manifest."))?,
        )?;
        Ok(records)
    }

    pub fn file_conflicts(&self, directory: &str, entries: &[Value]) -> io::Result<Value> {
        self.state().require_owner()?;
        let names = folder(directory, entries)?;
        let reply = self.file_request(
            "files.conflicts",
            json!({"directory":directory,"entries":entries}),
            30,
        )?;
        let paths = reply
            .as_array()
            .ok_or_else(|| invalid("Invalid replacement list."))?;
        if paths.len() > entries.len()
            || paths.iter().any(|entry| {
                !entry
                    .as_str()
                    .is_some_and(|s| names.contains(&s.replace('/', "\\").to_uppercase()))
            })
        {
            return Err(invalid(
                "Unexpected replacement outside the transfer manifest.",
            ));
        }
        Ok(reply)
    }

    pub fn create_directories(&self, directory: &str, entries: &[Value]) -> io::Result<()> {
        self.state().require_owner()?;
        folder(directory, entries)?;
        let reply = self.file_request(
            "files.createDirectories",
            json!({"directory":directory,"entries":entries}),
            30,
        )?;
        if reply["created"] != true {
            return Err(invalid("Directory creation was not confirmed."));
        }
        Ok(())
    }
}

fn folder(directory: &str, entries: &[Value]) -> io::Result<std::collections::HashSet<String>> {
    path_check(directory, true)?;
    if !Path::new(directory).is_absolute() {
        return Err(invalid("Expected an absolute upload directory."));
    }
    validate_entries(entries)
}

fn drop_destination(
    reply: &Value,
    stream: uuid::Uuid,
    x: i32,
    y: i32,
) -> io::Result<(String, Option<DesktopDrop>)> {
    let path = reply["directory"]
        .as_str()
        .filter(|v| Path::new(v).is_absolute())
        .ok_or_else(|| invalid("Invalid drop destination."))?;
    path_check(path, true)?;
    let position = (reply["desktop"] == true).then(|| DesktopDrop {
        stream,
        directory: path.to_owned(),
        x,
        y,
    });
    Ok((path.to_owned(), position))
}

/// Relative names are shared by the standalone controller and the Explorer
/// bridge. Never accept device aliases, empty components or rooted paths.
pub fn valid_transfer_name(relative: &str) -> bool {
    relative.encode_utf16().count() <= 259
        && !relative.contains(':')
        && !relative.split(['/', '\\']).any(str::is_empty)
        && path_check(relative, false).is_ok()
}

/// One FILEDESCRIPTORW for a Windows desktop drag.
pub fn transfer_descriptor(
    name: &str,
    directory: bool,
    size: u64,
    modified: u64,
) -> io::Result<[u8; 592]> {
    if !valid_transfer_name(name) {
        return Err(denied());
    }
    let mut out = [0; 592];
    let flags = if directory {
        0x80004024u32
    } else {
        0x80004064u32
    };
    out[..4].copy_from_slice(&flags.to_le_bytes());
    out[36] = if directory { 16 } else { 128 };
    out[56..64].copy_from_slice(&modified.to_le_bytes());
    out[64..68].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
    out[68..72].copy_from_slice(&(size as u32).to_le_bytes());
    for (pair, unit) in out[72..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(name.replace('/', "\\").encode_utf16())
    {
        pair.copy_from_slice(&unit.to_le_bytes());
    }
    Ok(out)
}

pub fn validate_entries(entries: &[Value]) -> io::Result<std::collections::HashSet<String>> {
    if !(1..=10000).contains(&entries.len()) {
        return Err(invalid("Invalid transfer manifest length."));
    }
    let mut names = std::collections::HashSet::new();
    for item in entries {
        let source = item["sourcePath"].as_str().ok_or_else(denied)?;
        let relative = item["relativePath"].as_str().ok_or_else(denied)?;
        path_check(source, false)?;
        if !Path::new(source).is_absolute()
            || !valid_transfer_name(relative)
            || !item["directory"].is_boolean()
            || item["size"].as_u64().is_none_or(|n| n > bulk::LIMIT)
            || !names.insert(relative.replace('/', "\\").to_uppercase())
        {
            return Err(invalid("Invalid transfer manifest entry."));
        }
    }
    Ok(names)
}

pub(crate) fn transfer_key(fingerprint: &str, remote: &str) -> String {
    digest(format!("{fingerprint}|{remote}"))
}

fn check_local(path: &Path) -> io::Result<()> {
    let value = path.to_str().ok_or_else(denied)?;
    path_check(value, false)?;
    if !path.is_absolute() {
        return Err(invalid("An absolute local file path is required."));
    }
    for parent in path.ancestors() {
        match fs::symlink_metadata(parent) {
            Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                return Err(denied());
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn open_local(path: &Path, write: bool, create: bool) -> io::Result<fs::File> {
    check_local(path)?;
    let f = OpenOptions::new()
        .read(true)
        .write(write)
        .create_new(create)
        .share_mode(if write { 0 } else { FILE_SHARE_READ })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the live file handle and output buffer are valid for this call.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if !f.metadata()?.is_file()
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (write && info.nNumberOfLinks != 1)
    {
        return Err(denied());
    }
    Ok(f)
}

fn existing(path: &Path) -> io::Result<Option<fs::File>> {
    match open_local(path, true, false) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn commit_local(temp: &Path, path: &Path, overwrite: bool) -> io::Result<()> {
    check_local(temp)?;
    check_local(path)?;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let from = wide(temp);
    let to = wide(path);
    let flags = MOVEFILE_WRITE_THROUGH
        | if overwrite {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    // SAFETY: both paths are NUL-free and terminated for the duration of this call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

async fn hash_file(file: &mut File) -> io::Result<String> {
    file.seek(SeekFrom::Start(0)).await?;
    let mut hash = Sha256::new();
    let mut buf = Zeroizing::new(vec![0; bulk::CHUNK]);
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:X}", hash.finalize()))
}

struct Current<'a> {
    state: &'a State,
    desktop: Desktop,
    canceled: &'a AtomicBool,
}

impl<'a> Current<'a> {
    fn new(session: &'a Session, remote: &str, canceled: &'a AtomicBool) -> io::Result<Self> {
        path_check(remote, false)?;
        let state = session.state();
        state.require_owner()?;
        let desktop = session.file_scope()?;
        let op = Self {
            state,
            desktop,
            canceled,
        };
        op.check()?;
        Ok(op)
    }

    async fn guarded<T>(&self, op: impl Future<Output = io::Result<T>>) -> io::Result<T> {
        tokio::select! {
            biased;
            _=cancelled(self.canceled)=>Err(io::ErrorKind::Interrupted.into()),
            e=self.state.lost(&self.desktop)=>Err(e),
            r=op=>r
        }
    }
}

impl TransferContext for Current<'_> {
    fn key(&self, remote: &str) -> String {
        transfer_key(&self.state.route.peer.fingerprint, remote)
    }

    fn check(&self) -> io::Result<()> {
        if self.canceled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.state.current(&self.desktop)
    }

    async fn open(&self) -> io::Result<Channel> {
        self.state
            .route
            .open(false)
            .await
            .map(|(channel, _)| channel)
    }

    fn request(&self, op: &'static str, args: Value) -> io::Result<wire::Request<'_>> {
        let mut req = self.state.request(op, args, 300)?;
        req.desktop_generation = self.desktop.generation;
        Ok(req)
    }

    async fn invoke(&self, op: &'static str, args: Value, seconds: u32) -> io::Result<Value> {
        self.state
            .on_desktop(&self.desktop, op, args, seconds)
            .await
    }
}

fn offset_size(value: &Value) -> io::Result<(u64, u64)> {
    let offset = value["offset"]
        .as_u64()
        .ok_or_else(|| invalid("Invalid transfer offset."))?;
    let size = value["size"]
        .as_u64()
        .ok_or_else(|| invalid("Invalid transfer size."))?;
    bulk::check(offset, size)?;
    Ok((offset, size))
}

fn verified(commit: &Value, hash: &str, size: u64) -> io::Result<VerifiedTransfer> {
    if commit["sha256"] != hash || commit["size"].as_u64() != Some(size) || !is_hex(hash, 64) {
        return Err(invalid("Upload verification failed."));
    }
    let path = commit["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("Missing committed file path."))?;
    Ok(VerifiedTransfer {
        path: path.into(),
        size,
        sha256: hash.into(),
    })
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resume {
    transfer: String,
    sha256: String,
    size: u64,
    path: String,
    #[serde(default)]
    overwrite: Option<bool>,
}

impl Resume {
    fn matches(&self, path: &str, hash: &str, size: u64, overwrite: bool) -> bool {
        self.path == path
            && self.sha256 == hash
            && self.size == size
            && self.overwrite.unwrap_or(true) == overwrite
            && is_hex(&self.transfer, 32)
    }
}

// A viewer lease and a saved connection authenticate separately. Share the
// transfer protocol, resume records, verification and local filesystem policy.
pub(crate) trait TransferContext {
    fn key(&self, remote: &str) -> String;
    fn check(&self) -> io::Result<()>;
    async fn open(&self) -> io::Result<Channel>;
    fn request(&self, op: &'static str, args: Value) -> io::Result<wire::Request<'_>>;
    async fn invoke(&self, op: &'static str, args: Value, seconds: u32) -> io::Result<Value>;

    async fn channel(&self, upload: bool, args: Value) -> io::Result<(Channel, String, Value)> {
        self.check()?;
        let mut client = timeout(Duration::from_secs(30), self.open())
            .await
            .map_err(expired)??;
        self.check()?;
        let req = self.request(
            if upload {
                "file.upload"
            } else {
                "file.download"
            },
            args,
        )?;
        timeout(Duration::from_secs(30), wire::send(&mut client, &req))
            .await
            .map_err(expired)??;
        let ready = timeout(bulk::IDLE, wire::reply(&mut client, &req.id))
            .await
            .map_err(expired)??;
        self.check()?;
        Ok((client, req.id, ready))
    }

    async fn upload(
        &self,
        local: &Path,
        remote: &str,
        overwrite: bool,
        progress: &mut impl FnMut(TransferProgress),
        root: &Path,
    ) -> io::Result<(VerifiedTransfer, Value)> {
        let file = open_local(local, false, false)?;
        let size = file.metadata()?.len();
        bulk::check(0, size)?;
        let mut input = File::from_std(file);
        let hash = hash_file(&mut input).await?;
        self.check()?;
        let key = self.key(remote);
        let uploads = root.join("uploads");
        let resume = uploads.join(format!("{key}.state"));
        check_local(&resume)?;
        fs::create_dir_all(&uploads)?;
        check_local(&resume)?;
        // Serialize attempts by this profile for the same remote path. Never
        // change an in-flight operation's overwrite policy on resume.
        let _lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE)
            .open(uploads.join(format!("{key}.lock")))?;
        let previous = match enrollment::read(&resume) {
            Ok(raw) => Some(
                serde_json::from_slice::<Resume>(&raw)
                    .map_err(|_| invalid("Invalid upload resume data."))?,
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let mut transfer = None;
        if let Some(old) = previous.filter(|p| p.matches(remote, &hash, size, overwrite)) {
            let status = self
                .invoke("upload.status", json!({"transfer":old.transfer}), 30)
                .await;
            match status {
                Ok(data) => {
                    if data["transfer"] != old.transfer || offset_size(&data)?.1 != size {
                        return Err(invalid("Inconsistent upload resume data."));
                    }
                    transfer = Some(old.transfer);
                }
                Err(e) if wire::remote_error_code(&e) == Some("operation_failed") => {
                    // A previous attempt may have completed before its reply arrived.
                    match self.invoke("file.info", json!({"path":remote}), 60).await {
                        Ok(data) if data["sha256"] == hash && data["size"] == size => {
                            let completed = verified(&data, &hash, size)?;
                            fs::remove_file(resume)?;
                            progress(TransferProgress {
                                transferred: size,
                                total: size,
                            });
                            return Ok((completed, data));
                        }
                        Ok(_) => (),
                        Err(e) if wire::remote_error_code(&e) == Some("operation_failed") => (),
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        }
        let transfer = if let Some(id) = transfer {
            id
        } else {
            self.check()?;
            let metadata = Resume {
                transfer: uuid::Uuid::new_v4().simple().to_string(),
                sha256: hash.clone(),
                size,
                path: remote.into(),
                overwrite: Some(overwrite),
            };
            let mut protected = Zeroizing::new(serde_json::to_vec(&metadata)?);
            enrollment::save_upload(root, &key, &mut protected)?;
            let reply = self
                .invoke("upload.begin", serde_json::to_value(&metadata)?, 30)
                .await?;
            if reply["transfer"] != metadata.transfer || reply["offset"] != 0 {
                return Err(invalid("Invalid upload reservation."));
            }
            metadata.transfer
        };
        let (mut channel, id, ready) = self.channel(true, json!({"transfer":transfer})).await?;
        let (offset, length) = offset_size(&ready)?;
        if length != size {
            return Err(invalid("Invalid upload resume size."));
        }
        input.seek(SeekFrom::Start(offset)).await?;
        bulk::send(&mut input, &mut channel, offset, size, progress).await?;
        let commit = timeout(bulk::IDLE, wire::reply(&mut channel, &id))
            .await
            .map_err(expired)??;
        self.check()?;
        let done = verified(&commit, &hash, size)?;
        fs::remove_file(resume)?;
        Ok((done, commit))
    }

    async fn download(
        &self,
        remote: &str,
        local: &Path,
        overwrite: bool,
        progress: &mut impl FnMut(TransferProgress),
    ) -> io::Result<VerifiedTransfer> {
        check_local(local)?;
        if !overwrite && local.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let local_text = local.to_str().ok_or_else(denied)?;
        let temp = PathBuf::from(format!(
            "{local_text}.rd-{}.partial",
            &self.key(remote)[..16]
        ));
        let metadata = temp.with_extension("partial.sha256");
        let partial = existing(&temp)?;
        let mut sidecar = existing(&metadata)?;
        let mut previous = String::new();
        if let Some(file) = sidecar.as_mut() {
            Read::take(file, 65).read_to_string(&mut previous)?;
            if !is_hex(&previous, 64) {
                previous.clear();
            }
        }
        let prior_size = match &partial {
            Some(file) if !previous.is_empty() => file.metadata()?.len(),
            _ => 0,
        };
        bulk::check(0, prior_size)?;
        let (mut channel, id, details) = self
            .channel(
                false,
                json!({"path":remote,"sha256":previous,"offset":prior_size}),
            )
            .await?;
        let (offset, size) = offset_size(&details)?;
        let hash = details["sha256"]
            .as_str()
            .filter(|h| is_hex(h, 64))
            .ok_or_else(|| invalid("Invalid remote SHA-256."))?;
        if offset > 0 && (offset != prior_size || previous != hash) {
            return Err(invalid("Unverified download offset."));
        }
        let output = match partial {
            Some(f) => f,
            None => open_local(&temp, true, true)?,
        };
        let mut marker = match sidecar {
            Some(f) => f,
            None => open_local(&metadata, true, true)?,
        };
        output.set_len(offset)?;
        let mut output = File::from_std(output);
        output.seek(SeekFrom::Start(offset)).await?;
        marker.set_len(0)?;
        std::io::Seek::rewind(&mut marker)?;
        marker.write_all(hash.as_bytes())?;
        marker.sync_all()?;
        bulk::receive(&mut channel, &mut output, offset, size, progress).await?;
        output.flush().await?;
        let reply = timeout(bulk::IDLE, wire::reply(&mut channel, &id))
            .await
            .map_err(expired)??;
        if reply["verified"] != true
            || reply["sha256"] != hash
            || output.metadata().await?.len() != size
            || hash_file(&mut output).await? != hash
        {
            drop(marker);
            fs::remove_file(&metadata)?;
            return Err(invalid(
                "Download hash mismatch. Retry to restart the transfer.",
            ));
        }
        self.check()?;
        drop(output.into_std().await);
        self.check()?;
        commit_local(&temp, local, overwrite)?;
        drop(marker);
        fs::remove_file(&metadata)?;
        Ok(VerifiedTransfer {
            path: local_text.to_owned(),
            size,
            sha256: hash.into(),
        })
    }
}

impl Session {
    pub fn upload(
        &self,
        local: impl AsRef<Path>,
        remote: &str,
        overwrite: bool,
        cancel: &AtomicBool,
        mut progress: impl FnMut(TransferProgress),
    ) -> io::Result<VerifiedTransfer> {
        let op = Current::new(self, remote, cancel)?;
        self.runtime
            .block_on(op.guarded(op.upload(
                local.as_ref(),
                remote,
                overwrite,
                &mut progress,
                &op.state.route.network.profile.root,
            )))
            .map(|(transfer, _)| transfer)
    }
    pub fn download(
        &self,
        remote: &str,
        local: impl AsRef<Path>,
        overwrite: bool,
        cancel: &AtomicBool,
        mut progress: impl FnMut(TransferProgress),
    ) -> io::Result<VerifiedTransfer> {
        let op = Current::new(self, remote, cancel)?;
        self.runtime.block_on(op.guarded(op.download(
            remote,
            local.as_ref(),
            overwrite,
            &mut progress,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_cli_resume_key_and_state_are_reusable() {
        let path = "folder/é.txt";
        assert_eq!(
            transfer_key(&"F".repeat(64), path),
            "BF2CF21640F19635D225944A1A4BE4DA7758F8035EC96EC5903344992510D17C"
        );
        let state: Resume = serde_json::from_value(json!({
            "transfer":"a".repeat(32), "sha256":"B".repeat(64), "size":9, "path":path, "overwrite":true
        })).unwrap();
        assert!(state.matches(path, &"B".repeat(64), 9, true));
        assert!(!state.matches(path, &"B".repeat(64), 9, false));
    }

    #[test]
    fn virtual_file_descriptor_encodes_unicode_and_split_size() {
        let name = "folder/café.bin";
        let out = transfer_descriptor(name, false, 5 << 30, 731).unwrap();
        assert_eq!(&out[64..72], &[1, 0, 0, 0, 0, 0, 0, 64]);
        assert_eq!(out[84], b'\\');
        assert_eq!(out[92], 233);
        assert!(
            out[72 + name.encode_utf16().count() * 2..]
                .iter()
                .all(|n| *n == 0)
        );
    }

    #[test]
    fn viewer_drop_keeps_the_desktop_point_and_only_top_level_names() {
        let stream = uuid::Uuid::new_v4();
        let mut reply = json!({"directory":r"C:\Test","desktop":true});
        let (_, placement) = drop_destination(&reply, stream, -70, 18).unwrap();
        let placement = placement.unwrap();
        let roots = [
            PathBuf::from(r"D:\local\first.txt"),
            PathBuf::from(r"D:\local\folder"),
        ];
        assert_eq!(
            placement.request(stream, &roots).unwrap(),
            json!({"directory":r"C:\Test","names":["first.txt","folder"],"x":-70,"y":18})
        );
        assert!(placement.request(uuid::Uuid::new_v4(), &roots).is_err());
        assert!(
            placement
                .request(stream, &[PathBuf::from(r"D:\local\NUL")])
                .is_err()
        );
        reply["desktop"] = false.into();
        assert!(drop_destination(&reply, stream, 0, 0).unwrap().1.is_none());
    }

    #[test]
    fn path_boundaries_and_upload_policy_are_preserved() {
        assert!(valid_transfer_name(r"folder\café.txt"));
        for invalid in [
            r"\file",
            "a//b",
            "C:/file",
            "dir/LPT².txt",
            "a/../b",
            &"x".repeat(260),
        ] {
            assert!(!valid_transfer_name(invalid));
        }
        let dest = |reply: Value| drop_destination(&reply, uuid::Uuid::new_v4(), 0, 0);
        let (path, position) = dest(json!({"directory":r"C:\Test"})).unwrap();
        assert_eq!(path, r"C:\Test");
        assert!(position.is_none());
        assert!(dest(json!({"directory":r"folder\other"})).is_err());
        assert!(dest(json!({"directory":r"C:\folder\..\other"})).is_err());
        for value in [
            "",
            r"..\other",
            r"folder\..\other",
            r"a.txt:stream",
            r"\\.\pipe\name",
            r"C:relative",
            r"NUL.txt",
        ] {
            assert!(path_check(value, false).is_err());
        }
        assert!(
            path_check("", true).is_ok()
                && path_check(r"C:\Users\user\Desktop\file.txt", false).is_ok()
        );
        let hash = "A".repeat(64);
        let state = Resume {
            transfer: "B".repeat(32),
            sha256: hash.clone(),
            size: 3,
            path: "folder/a".into(),
            overwrite: None,
        };
        assert!(state.matches("folder/a", &hash, 3, true));
        assert!(!state.matches("folder/a", &hash, 3, false));
        let commit = json!({"sha256":hash,"path":"folder/a","size":3});
        assert!(verified(&commit, &hash, 3).is_ok());
        assert!(
            verified(&commit, &hash, 4).is_err() && verified(&commit, &"F".repeat(64), 3).is_err()
        );
    }
    #[test]
    fn download_never_replaces_an_existing_destination_without_consent() {
        let dir = std::env::temp_dir().join(format!("rd-controller-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let temp = dir.join("file.partial");
        let dest = dir.join("file");
        fs::write(&temp, b"new").unwrap();
        fs::write(&dest, b"old").unwrap();
        assert!(commit_local(&temp, &dest, false).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        commit_local(&temp, &dest, true).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        fs::remove_file(dest).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
