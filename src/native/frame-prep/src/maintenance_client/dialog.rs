//! The installed desktop drives this model on the modal thread. Background
//! work owns its inputs and cannot write to a dismissed or superseded page.
use super::*;
use rd_controller::catalog::{self, Entry};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

mod picker;
mod view;

struct Choice {
    name: String,
    id: String,
    version: String,
    hash: String,
}

impl From<Entry> for Choice {
    fn from(entry: Entry) -> Self {
        Self {
            name: format!("{}  ·  {}", entry.name, entry.version),
            id: entry.id,
            version: entry.version,
            hash: entry.sha256,
        }
    }
}

#[derive(Default)]
struct Model {
    computer: String,
    language: usize,
    debugger: bool,
    rollback: bool,
    packages: Vec<Choice>,
    selected: usize,
    release: Option<Choice>,
    device: Option<Device>,
    jobs: Vec<Job>,
    loaded: bool,
    busy: bool,
    offline: bool,
    target_changed: bool,
    account_changed: bool,
    error: Option<String>,
    queued: bool,
}

impl Model {
    // Keep repair and job history bound to the displayed PC and account.
    fn refresh(&mut self, fingerprint: &str, status: Status) {
        let mut matches = status
            .devices
            .into_iter()
            .filter(|d| d.fingerprint == fingerprint);
        let mut current = matches.next();
        self.offline = matches.next().is_some();
        if self.offline {
            return;
        }
        if let Some(old) = &self.device {
            self.target_changed = current.as_ref().is_none_or(|d| d.target != old.target);
            self.account_changed = !old.account.is_empty()
                && current.as_ref().is_none_or(|d| d.account != old.account);
            if self.target_changed {
                return;
            }
            if self.account_changed
                && let Some(d) = &mut current
            {
                d.account.clone_from(&old.account);
                d.account_name.clone_from(&old.account_name);
            }
        }
        self.device = current;
        self.jobs = status.jobs;
    }
}

enum Update {
    Loaded(Option<Status>, Vec<Choice>, Option<Choice>),
    Refreshed(Status),
    Removed(String),
    Submitted,
}

fn load(client: &Controller, cancelled: &(dyn Fn() -> bool + Sync)) -> io::Result<Update> {
    // Fetch independently so an unavailable catalog cannot prevent repair.
    thread::scope(|scope| {
        let apps = thread::Builder::new().spawn_scoped(scope, || client.catalog_list(cancelled))?;
        let repair = thread::Builder::new().spawn_scoped(scope, || release(client, cancelled))?;
        let current = status(client, cancelled).ok();
        let packages = apps
            .join()
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
            .into_iter()
            .map(Choice::from)
            .collect();
        let release = repair.join().ok().and_then(Result::ok).map(|rd| Choice {
            name: String::new(),
            id: DEBUGGER.into(),
            version: rd.version,
            hash: rd.sha256,
        });
        Ok(Update::Loaded(current, packages, release))
    })
}

// Dropping the owner cancels outstanding work. The detached worker keeps
// its inputs alive until it has stopped using them.
struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Worker<T> {
    _cancel: CancelOnDrop,
    task: thread::JoinHandle<T>,
}

impl<T: Send + 'static> Worker<T> {
    fn spawn(
        work: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> T + Send + 'static,
    ) -> io::Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let task = thread::Builder::new().spawn(move || work(&|| flag.load(Ordering::Acquire)))?;
        Ok(Self {
            _cancel: CancelOnDrop(cancel),
            task,
        })
    }
}

enum Prompt {
    Remove(String),
    Rollback(Submission),
}

#[derive(Deserialize)]
struct Start {
    root: PathBuf,
    fingerprint: String,
    computer: String,
    language: usize,
}

struct Page {
    root: PathBuf,
    fingerprint: String,
    model: Model,
    prompt: Option<Prompt>,
    worker: Option<Worker<io::Result<Update>>>,
    picker: Option<picker::Picker>,
    due: Instant,
    output: Vec<u8>,
}

impl Page {
    fn new(start: Start) -> Option<Self> {
        (start.root.is_absolute() && digest_id(&start.fingerprint) && start.language < 3).then(
            || Self {
                root: start.root,
                fingerprint: start.fingerprint,
                model: Model {
                    computer: start.computer,
                    language: start.language,
                    ..Model::default()
                },
                prompt: None,
                worker: None,
                picker: None,
                due: Instant::now(),
                output: Vec::new(),
            },
        )
    }

    fn start(
        &mut self,
        work: impl FnOnce(&Controller, &(dyn Fn() -> bool + Sync)) -> io::Result<Update>
        + Send
        + 'static,
    ) -> io::Result<()> {
        let root = self.root.clone();
        // A mutation replaces any older status read. Its late reply is discarded.
        self.worker = Some(Worker::spawn(move |cancel| {
            let client = catalog::online(catalog::authorize(&root)?)?;
            work(&client, cancel)
        })?);
        Ok(())
    }

    fn submit(&mut self, request: Submission) -> io::Result<()> {
        self.model.busy = true;
        self.start(move |client, cancel| {
            client.maintenance_submit(request, cancel)?;
            Ok(Update::Submitted)
        })
    }

    fn tick(&mut self) -> io::Result<bool> {
        if let Some(worker) = &self.worker {
            if !worker.task.is_finished() {
                return Ok(false);
            }
        } else {
            if Instant::now() >= self.due {
                if self.model.loaded {
                    self.start(|client, cancel| status(client, cancel).map(Update::Refreshed))?;
                } else {
                    self.start(load)?;
                }
            }
            return Ok(false);
        }
        let worker = self.worker.take().ok_or(io::ErrorKind::InvalidData)?;
        let result = worker.task.join().map_err(|_| io::ErrorKind::Other)?;
        let m = &mut self.model;
        self.due = Instant::now() + Duration::from_secs(5);
        m.error = None;
        m.queued = false;
        match result {
            Ok(Update::Loaded(current, packages, release)) => {
                m.packages = packages;
                m.release = release;
                m.offline = current.is_none();
                if let Some(status) = current {
                    m.refresh(&self.fingerprint, status);
                }
            }
            Ok(Update::Refreshed(status)) => m.refresh(&self.fingerprint, status),
            Ok(Update::Removed(id)) => {
                m.packages.retain(|p| p.id != id);
                m.selected = 0;
            }
            Ok(Update::Submitted) => {
                m.queued = true;
                self.due = Instant::now();
            }
            Err(e) if m.busy => m.error = Some(e.to_string()),
            Err(_) => m.offline = true,
        }
        m.loaded = true;
        m.busy = false;
        Ok(true)
    }

    fn open_picker(&mut self, browse: bool) -> Value {
        let picker = picker::Picker::new(browse);
        let child = picker.display(&self.model);
        self.picker = Some(picker);
        json!({"child":child})
    }

    fn step(&mut self, action: u64, input: &[u8]) -> io::Result<Option<Value>> {
        let invalid = io::ErrorKind::InvalidInput;
        if let Some(picker) = &mut self.picker {
            if action != 2 {
                match picker.step(action, input, &self.model, &self.root)? {
                    picker::Reply::Continue(reply) => return Ok(reply),
                    picker::Reply::Added(entry) => {
                        entry.verify_signed()?;
                        let m = &mut self.model;
                        m.packages.retain(|p| p.id != entry.id);
                        m.selected = m.packages.len();
                        m.packages.push((*entry).into());
                    }
                }
            }
            self.picker = None;
            return Ok(Some(json!({"done":true})));
        }
        if let Some(prompt) = self.prompt.take() {
            match (action, prompt) {
                (8, _) => {} // declined or closed
                (7, Prompt::Rollback(request)) => self.submit(request)?,
                (7, Prompt::Remove(id)) => {
                    self.model.busy = true;
                    self.start(move |client, cancel| {
                        client.catalog_remove(&id, cancel)?;
                        Ok(Update::Removed(id))
                    })?;
                }
                _ => return Err(invalid.into()),
            }
        } else if action == 1 {
            if !self.tick()? {
                return Ok(None);
            }
        } else if !self.model.busy {
            let m = &mut self.model;
            match action {
                0 | 11 => {} // initial paint or return from Add Application
                3 | 4 => m.debugger = action == 4,
                6 if !m.debugger && m.loaded => return Ok(Some(self.open_picker(false))),
                6 => {
                    let order = m.submission().ok_or(invalid)?;
                    if m.debugger && m.rollback {
                        self.prompt = Some(Prompt::Rollback(order));
                        return Ok(Some(
                            json!({"confirm":m.text("MaintRollbackConfirm").replace("{0}", &m.computer)}),
                        ));
                    }
                    self.submit(order)?;
                }
                _ if action as u32 == 5 && m.loaded => {
                    let index = (action >> 32) as usize;
                    if m.debugger && index < 2 {
                        m.rollback = index == 1;
                    } else if m.debugger {
                        return Err(invalid.into());
                    } else if index < m.packages.len().max(1) {
                        m.selected = index;
                    } else {
                        match index - m.packages.len().max(1) {
                            command @ (0 | 1) => {
                                return Ok(Some(self.open_picker(command == 1)));
                            }
                            2 => {
                                let item = m.packages.get(m.selected).ok_or(invalid)?;
                                self.prompt = Some(Prompt::Remove(item.id.clone()));
                                return Ok(Some(
                                    json!({"confirm":m.text("MaintRemoveConfirm").replace("{0}", &item.name)}),
                                ));
                            }
                            _ => return Err(invalid.into()),
                        }
                    }
                }
                _ => return Err(invalid.into()),
            }
        }
        Ok(Some(json!({"view":self.model.display()})))
    }
}

/// # Safety
/// The caller lends a readable UTF-8 request and releases the returned page once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_page_open(
    input: *const u8,
    len: usize,
) -> *mut std::ffi::c_void {
    if input.is_null() || !(1..=256 * 1024).contains(&len) {
        return std::ptr::null_mut();
    }
    let bytes = unsafe { std::slice::from_raw_parts(input, len) };
    serde_json::from_slice(bytes)
        .ok()
        .and_then(Page::new)
        .map_or(std::ptr::null_mut(), |p| Box::into_raw(Box::new(p)).cast())
}

/// # Safety
/// The modal thread exclusively owns this live page. Output is borrowed until
/// the next step or close. Input, if present, is readable for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_page_step(
    page: *mut std::ffi::c_void,
    action: u64,
    input: *const u8,
    len: usize,
    data: *mut *const u8,
) -> i32 {
    if page.is_null() || data.is_null() || len > 4 * 32768 || (len != 0 && input.is_null()) {
        return -1;
    }
    let page = unsafe { &mut *page.cast::<Page>() };
    let bytes = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(input, len) }
    };
    match page.step(action, bytes) {
        Ok(None) => 0,
        Ok(Some(value)) => {
            page.output = value.to_string().into_bytes();
            unsafe { *data = page.output.as_ptr() };
            page.output.len() as i32
        }
        Err(_) => -1,
    }
}

/// # Safety
/// Pass only a live page from rd_maintenance_page_open, exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_maintenance_page_close(page: *mut std::ffi::c_void) {
    if !page.is_null() {
        drop(unsafe { Box::from_raw(page.cast::<Page>()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_opens_only_the_catalog_and_rollback_requires_confirmation() {
        let fingerprint = "F".repeat(64);
        let mut page = Page::new(Start {
            root: std::env::temp_dir(),
            computer: "Example PC".into(),
            fingerprint: fingerprint.clone(),
            language: 1,
        })
        .unwrap();
        let status = |account: &str| {
            serde_json::from_value(json!({
                "devices":[{"fingerprint":fingerprint,"target":"A".repeat(64),
                    "account":account.repeat(64),"accountName":account,"active":true,
                    "version":"1.0.0","sha256":"D".repeat(64)}],"jobs":[]
            }))
            .unwrap()
        };
        let m = &mut page.model;
        m.loaded = true;
        m.packages.push(Choice {
            name: "Fixture".into(),
            id: "app-fixture".into(),
            version: "1.4.0".into(),
            hash: "C".repeat(64),
        });
        m.refresh(&fingerprint, status("A"));
        assert!(m.submission().is_none());
        let picker = page.step(6, &[]).unwrap().unwrap();
        assert!(picker["child"]["Add"].is_object());
        assert!(page.worker.is_none());
        page.step(2, &[]).unwrap();
        let m = &mut page.model;
        m.refresh(&fingerprint, status("B"));
        assert!(m.submission().is_none());
        assert_eq!(m.display()["Identity"], "A");
        page.step(4, &[]).unwrap();
        page.step((1 << 32) | 5, &[]).unwrap();
        let prompt = page.step(6, &[]).unwrap().unwrap();
        assert!(prompt["confirm"].as_str().unwrap().contains("Example PC"));
        assert!(page.worker.is_none());
        page.step(8, &[]).unwrap();
        assert!(page.step(7, &[]).is_err());
        assert!(page.worker.is_none());
    }
}
