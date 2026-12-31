//! Opt-in text sharing belongs to one grant. Notifications contain no text.
//! Only a pending authenticated read may open the clipboard for a new copy.
use super::{DENIED, INVALID};
use crate::clipboard::{self, Event, Session, Window};
use serde_json::{Value, json};
use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};
use windows_sys::Win32::Foundation::HWND;
use zeroize::Zeroizing;

const POLL: Duration = Duration::from_secs(20);
const EXPIRE: Duration = Duration::from_secs(35);
type Permit = Arc<dyn Fn() -> bool + Send + Sync>;
type Work = Box<dyn FnOnce(&mut Session, HWND) + Send>;
type Ready = oneshot::Receiver<io::Result<Zeroizing<String>>>;

fn allowed(current: &Permit) -> bool {
    current() && rd_local_api::trial::active_user()
}

#[derive(Clone, Default)]
pub(super) struct Clipboard(Arc<Mutex<Option<Arc<Binding>>>>);

#[derive(Default)]
struct Listener {
    handle: AtomicUsize,
    paused: AtomicBool,
}

impl Listener {
    fn close(&self) {
        self.paused.store(true, Ordering::Release);
        Window::post(self.handle.swap(0, Ordering::AcqRel), true);
    }

    fn active(&self) -> bool {
        !self.paused.load(Ordering::Acquire)
    }
}

struct Binding {
    id: OnceLock<Zeroizing<String>>,
    owner: Arc<Listener>,
    commands: mpsc::SyncSender<Work>,
    changed: watch::Receiver<u64>,
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.owner.close();
    }
}

impl Binding {
    fn start(current: Permit) -> io::Result<(Arc<Self>, Ready)> {
        let (commands, queue) = mpsc::sync_channel::<Work>(4);
        let (notify, changed) = watch::channel(0u64);
        let (ready, answer) = oneshot::channel();
        let owner = Arc::new(Listener::default());
        let listener = owner.clone();
        std::thread::Builder::new()
            .name("RD clipboard".into())
            .spawn(move || {
                let open = || {
                    if !listener.active() || !allowed(&current) {
                        return Err(DENIED.into());
                    }
                    let window = Window::open()?;
                    let session = Session::begin()?;
                    Ok((window, session))
                };
                let (window, mut state) = match open() {
                    Ok(pair) => pair,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                drop(current);
                listener
                    .handle
                    .store(window.handle() as usize, Ordering::Release);
                if !listener.active() || ready.send(Ok(Zeroizing::new(state.id()))).is_err() {
                    listener.close();
                    return;
                }
                let mut last = Instant::now();
                window.run(|event| {
                    if !listener.active() || last.elapsed() >= EXPIRE {
                        return false;
                    }
                    match event {
                        Event::Changed => notify.send_modify(|n| *n = n.wrapping_add(1)),
                        Event::Work => {
                            if let Ok(job) = queue.try_recv() {
                                last = Instant::now();
                                job(&mut state, window.handle());
                            }
                        }
                        Event::Tick => {
                            if !rd_local_api::trial::active_user() {
                                return false;
                            }
                        }
                    }
                    listener.active()
                });
                listener.close();
            })?;
        Ok((
            Arc::new(Self {
                id: OnceLock::new(),
                owner,
                commands,
                changed,
            }),
            answer,
        ))
    }

    fn matches(&self, id: &str) -> bool {
        self.owner.active() && self.id.get().is_some_and(|s| s.as_str() == id)
    }

    async fn invoke<T: Send + 'static>(
        &self,
        current: &Permit,
        job: impl FnOnce(&mut Session, HWND) -> T + Send + 'static,
    ) -> io::Result<T> {
        if !self.owner.active() || !allowed(current) {
            return Err(DENIED.into());
        }
        let (result, answer) = oneshot::channel();
        let permit = current.clone();
        let owner = self.owner.clone();
        self.commands
            .try_send(Box::new(move |state, hwnd| {
                if !result.is_closed() && owner.active() && allowed(&permit) {
                    let _ = result.send(job(state, hwnd));
                }
            }))
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        if !Window::post(self.owner.handle.load(Ordering::Acquire), false) {
            self.owner.close();
            return Err(DENIED.into());
        }
        let item = tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
            .map_err(|_| DENIED)?;
        if !self.owner.active() || !allowed(current) {
            return Err(DENIED.into());
        }
        Ok(item)
    }

    async fn read(&self, current: &Permit, after: i64) -> io::Result<Value> {
        let mut changed = self.changed.clone();
        let start = Instant::now();
        loop {
            changed.borrow_and_update();
            let latest = self
                .invoke(current, move |session, hwnd| {
                    clipboard::changed(session, hwnd);
                    session.latest_after(after)
                })
                .await?;
            if let Some((version, text)) = latest {
                return Ok(json!({"change":{"version":version,"text":text}}));
            }
            loop {
                if !self.owner.active() || !allowed(current) {
                    return Err(DENIED.into());
                }
                let Some(left) = POLL.checked_sub(start.elapsed()) else {
                    return Ok(json!({"change":null}));
                };
                match tokio::time::timeout(left.min(Duration::from_millis(250)), changed.changed())
                    .await
                {
                    Ok(Ok(())) => break,
                    Ok(Err(_)) => return Err(DENIED.into()),
                    Err(_) => {}
                }
            }
        }
    }

    async fn write(&self, current: &Permit, version: i64, text: &str) -> io::Result<Value> {
        if text.contains('\0') || text.encode_utf16().count() > 512 * 1024 {
            return Err(INVALID.into());
        }
        let units = Arc::new(Zeroizing::new(text.encode_utf16().collect::<Vec<_>>()));
        for attempt in 0..=10 {
            let copy = units.clone();
            let result = self
                .invoke(current, move |session, hwnd| {
                    clipboard::apply(session, hwnd, version, &copy, attempt)
                })
                .await?;
            match result {
                0 | 1 => return Ok(json!({"applied":true})),
                100 => tokio::time::sleep(Duration::from_millis(100)).await,
                -2 => return Err(io::ErrorKind::WouldBlock.into()),
                _ => return Err(INVALID.into()),
            }
        }
        Err(io::ErrorKind::WouldBlock.into())
    }
}

impl Clipboard {
    pub(super) fn pause(&self) {
        if let Ok(mut guard) = self.0.lock()
            && let Some(previous) = guard.take()
        {
            previous.owner.close();
        }
    }

    pub(super) async fn call(
        &self,
        op: &str,
        args: &Value,
        current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> io::Result<Value> {
        let current: Permit = Arc::new(current);
        if !allowed(&current) {
            return Err(DENIED.into());
        }
        if op == "clipboard.begin" {
            let (binding, ready) = Binding::start(current.clone())?;
            if let Some(previous) = self.0.lock().map_err(|_| DENIED)?.replace(binding.clone()) {
                previous.owner.close();
            }
            let id = tokio::time::timeout(Duration::from_secs(5), ready)
                .await
                .map_err(|_| io::ErrorKind::TimedOut)?
                .map_err(|_| DENIED)??;
            if !binding.owner.active() || !allowed(&current) {
                binding.owner.close();
                return Err(DENIED.into());
            }
            let reply = json!({"session":id.as_str()});
            binding.id.set(id).map_err(|_| DENIED)?;
            return Ok(reply);
        }
        let id = args["session"]
            .as_str()
            .filter(|s| s.len() == 32)
            .ok_or(DENIED)?;
        let binding = self
            .0
            .lock()
            .map_err(|_| DENIED)?
            .clone()
            .filter(|b| b.matches(id))
            .ok_or(DENIED)?;
        match op {
            "clipboard.read" => {
                binding
                    .read(
                        &current,
                        args["after"].as_i64().filter(|n| *n >= 0).ok_or(INVALID)?,
                    )
                    .await
            }
            "clipboard.write" => {
                binding
                    .write(
                        &current,
                        args["version"].as_i64().filter(|n| *n > 0).ok_or(INVALID)?,
                        args["text"].as_str().ok_or(INVALID)?,
                    )
                    .await
            }
            _ => Err(INVALID.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn revoked_requests_never_create_a_listener() {
        let clipboard = Clipboard::default();
        for operation in ["clipboard.begin", "clipboard.read", "clipboard.write"] {
            let error = clipboard
                .call(operation, &json!({}), || false)
                .await
                .unwrap_err();
            assert_eq!(error.kind(), DENIED);
        }
        assert!(clipboard.0.lock().unwrap().is_none());
    }
    #[test]
    fn pausing_invalidates_every_copy_of_the_binding() {
        let (commands, _) = mpsc::sync_channel(1);
        let (_, changed) = watch::channel(0);
        let binding = Arc::new(Binding {
            id: OnceLock::new(),
            owner: Arc::default(),
            commands,
            changed,
        });
        let id = "A".repeat(32);
        binding.id.set(Zeroizing::new(id.clone())).unwrap();
        let clipboard = Clipboard::default();
        clipboard.0.lock().unwrap().replace(binding.clone());
        assert!(binding.matches(&id));
        assert!(!binding.matches(&"B".repeat(32)));
        clipboard.clone().pause();
        assert!(!binding.matches(&id));
    }
}
