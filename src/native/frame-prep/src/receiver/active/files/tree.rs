use super::{Current, DENIED, INVALID, Locations, check, paths, text, wire};
use crate::{desktop_state, explorer};
use rd_controller::{valid_transfer_name, validate_transfer_entries};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc as answer,
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::{Semaphore, mpsc};
use windows::Win32::Foundation::POINT;

const MAX_ITEMS: usize = 10_000;

#[derive(Default)]
struct Records {
    values: Vec<Value>,
    bytes: usize,
}
impl Records {
    fn push(&mut self, row: Value) -> io::Result<()> {
        self.bytes += serde_json::to_vec(&row)?.len() + 1;
        if self.bytes > wire::MAX_FRAME - 1024 || self.values.len() >= MAX_ITEMS {
            return Err(INVALID.into());
        }
        self.values.push(row);
        Ok(())
    }

    fn visit(
        &mut self,
        path: &Path,
        relative: &str,
        recurse: bool,
        current: Current<'_>,
    ) -> io::Result<()> {
        check(current)?;
        if !valid_transfer_name(relative) {
            return Err(INVALID.into());
        }
        let entry = paths::open(path, false)?;
        let meta = entry.metadata()?;
        let directory = meta.is_dir();
        let modified = OffsetDateTime::from(meta.modified()?)
            .format(&Rfc3339)
            .map_err(|_| INVALID)?;
        if !recurse {
            return self.push(json!({"name":relative,"path":path,"directory":directory,
                "size":(!directory).then_some(meta.len()),"modifiedUtc":modified}));
        }
        let size = if directory { 0 } else { meta.len() };
        self.push(json!({"sourcePath":path,"relativePath":relative,"directory":directory,"size":size,"modifiedUtc":modified}))?;
        if directory {
            let mut children = Vec::new();
            for item in fs::read_dir(path)? {
                check(current)?;
                if children.len() >= MAX_ITEMS - self.values.len() {
                    return Err(INVALID.into());
                }
                let name = item?.file_name().into_string().map_err(|_| INVALID)?;
                children.push(name);
            }
            children.sort_by_cached_key(|s| s.to_uppercase().encode_utf16().collect::<Vec<_>>());
            for name in children {
                self.visit(
                    &path.join(&name),
                    &format!(r"{relative}\{name}"),
                    true,
                    current,
                )?;
            }
        }
        Ok(())
    }
}

impl Locations {
    fn listing(&self, args: &Value, current: Current<'_>) -> io::Result<Value> {
        let name = args
            .get("path")
            .map(Value::as_str)
            .unwrap_or(Some(""))
            .ok_or(INVALID)?;
        let directory = self.resolve(name, true)?;
        let _held = paths::pin(&directory, directory == self.workspace, current)?;
        let mut records = Records::default();
        for entry in fs::read_dir(directory)?.take(1000) {
            let item = entry?;
            let name = item.file_name().into_string().map_err(|_| INVALID)?;
            records.visit(&item.path(), &name, false, current)?;
        }
        Ok(Value::Array(records.values))
    }

    fn manifest(&self, args: &Value, current: Current<'_>) -> io::Result<Value> {
        let paths = args["paths"]
            .as_array()
            .filter(|v| (1..=256).contains(&v.len()))
            .ok_or(INVALID)?;
        let mut seen = HashSet::new();
        let mut records = Records::default();
        for value in paths {
            let path = self.resolve(value.as_str().ok_or(INVALID)?, false)?;
            if !seen.insert(path.to_str().ok_or(INVALID)?.to_uppercase()) {
                continue;
            }
            let _held = paths::pin(path.parent().ok_or(INVALID)?, false, current)?;
            let name = path.file_name().and_then(|n| n.to_str()).ok_or(INVALID)?;
            records.visit(&path, name, true, current)?;
        }
        validate_transfer_entries(&records.values)?;
        Ok(Value::Array(records.values))
    }

    fn destinations(&self, args: &Value, create: bool, current: Current<'_>) -> io::Result<Value> {
        let directory = text(args, "directory")?;
        if !Path::new(directory).is_absolute() {
            return Err(INVALID.into());
        }
        let directory = self.resolve(directory, true)?;
        let entries = args["entries"].as_array().ok_or(INVALID)?;
        validate_transfer_entries(entries)?;
        let files: HashSet<_> = entries
            .iter()
            .filter(|v| v["directory"] == false)
            .map(|v| text(v, "relativePath").map(|s| s.replace('/', r"\").to_uppercase()))
            .collect::<io::Result<_>>()?;
        let mut conflicts = Vec::new();
        let mut directories = Vec::new();
        // Preflight the complete tree, even when entries are out of order.
        for item in entries {
            check(current)?;
            let name = text(item, "relativePath")?;
            let relative = name.replace('/', r"\");
            if Path::new(&relative)
                .ancestors()
                .skip(1)
                .any(|p| files.contains(&p.to_string_lossy().to_uppercase()))
            {
                return Err(INVALID.into());
            }
            let target = directory.join(relative);
            let folder = item["directory"] == true;
            if paths::preflight(&target, folder, current)? && !folder {
                conflicts.push(name)
            }
            if create && folder {
                directories.push(target)
            }
        }
        if create {
            for target in directories {
                paths::pin(&target, true, current)?;
            }
            Ok(json!({"created":true}))
        } else {
            Ok(json!(conflicts))
        }
    }

    pub(super) fn desktop_items(&self, args: &Value) -> io::Result<Vec<PathBuf>> {
        let directory = self.resolve(text(args, "directory")?, true)?;
        if self.desktop.as_ref() != Some(&directory) {
            return Err(DENIED.into());
        }
        let names = args["names"]
            .as_array()
            .filter(|v| (1..=256).contains(&v.len()))
            .ok_or(INVALID)?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for name in names {
            let value = name.as_str().ok_or(INVALID)?;
            if value.contains(['/', '\\']) || !valid_transfer_name(value) {
                return Err(INVALID.into());
            }
            if seen.insert(value.to_uppercase()) {
                out.push(directory.join(value))
            }
        }
        Ok(out)
    }

    async fn shell(&self, op: &str, args: &Value, current: Current<'_>) -> io::Result<Value> {
        let coord = |name: &str| {
            args[name]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or(INVALID)
        };
        let point = POINT {
            x: coord("x")?,
            y: coord("y")?,
        };
        let desktop = self.desktop.as_ref().ok_or(DENIED)?;
        if op == "shell.positionDesktop" {
            let items = self.desktop_items(args)?;
            let mut held = paths::pin(desktop, false, current)?;
            for item in &items {
                held.push(paths::open(item, false)?)
            }
            sta(current, move |authorized| {
                let _held = held;
                explorer::position(point, &items, authorized).map_err(io::Error::other)
            })
            .await?;
            return Ok(json!({"positioned":true}));
        }
        let target = op == "shell.dropTarget";
        let base = desktop.to_str().ok_or(INVALID)?.to_owned();
        let locations = self.clone();
        let result = sta(current, move |authorized| {
            explorer::query(point, target, base, |name| {
                let directory = locations.resolve(name, true).ok()?;
                paths::pin(&directory, false, authorized).ok()
            })
            .map_err(io::Error::other)
        })
        .await?;
        let directory = self.resolve(&result.directory, true)?;
        let _held = paths::pin(&directory, false, current)?;
        let mut selected = Records::default();
        for name in result.paths {
            if !Path::new(&name).is_absolute() {
                return Err(INVALID.into());
            }
            let path = self.resolve(&name, false)?;
            let _parents = paths::pin(path.parent().ok_or(INVALID)?, false, current)?;
            paths::open(&path, false)?;
            selected.push(json!(path))?;
        }
        Ok(json!({"directory":directory,"desktop":result.desktop,"paths":selected.values}))
    }

    pub(super) async fn tree(
        &self,
        op: &str,
        args: &Value,
        current: Current<'_>,
    ) -> io::Result<Value> {
        if op.starts_with("shell.") {
            return self.shell(op, args, current).await;
        }
        tokio::task::block_in_place(|| match op {
            "files" => self.listing(args, current),
            "files.manifest" => self.manifest(args, current),
            "files.conflicts" | "files.createDirectories" => {
                self.destinations(args, op == "files.createDirectories", current)
            }
            _ => Err(INVALID.into()),
        })
    }
}

// A stalled shell may outlive this request. Keep its worker bounded and have
// it re-check the live grant on the receiving task before positioning items.
async fn sta<T: Send + 'static>(
    current: Current<'_>,
    work: impl FnOnce(Current<'_>) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    static WORKERS: Semaphore = Semaphore::const_new(2);
    let permit = WORKERS.acquire().await.map_err(|_| DENIED)?;
    check(current)?;
    let (tx, mut rx) = mpsc::channel::<answer::SyncSender<bool>>(1);
    let mut worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let authorized = || {
            let (reply, wait) = answer::sync_channel(1);
            tx.try_send(reply).is_ok()
                && wait.recv_timeout(Duration::from_secs(1)).unwrap_or(false)
                && desktop_state::bound_to_default()
        };
        if !authorized() {
            return Err(DENIED.into());
        }
        let result = work(&authorized)?;
        if !authorized() {
            return Err(DENIED.into());
        }
        Ok(result)
    });
    loop {
        tokio::select! {
            result=&mut worker=>return result.map_err(io::Error::other)?,
            Some(reply)=rx.recv()=>{let _=reply.send(current());}
        }
    }
}
