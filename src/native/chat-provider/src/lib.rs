//! User-initiated, view-only questions about one already-shared frame. No
//! device, screen capture, input, tools or generic HTTP interface is exposed.
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    runtime::Builder,
    time::{sleep, timeout},
};
use zeroize::Zeroizing;

mod auth;
mod http;
mod responses;
mod vault;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    SignIn,
    Restricted,
    Limit,
    Unsupported,
    InvalidReply,
    Unavailable,
    Cancelled,
}
type Result<T> = std::result::Result<T, Error>;
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Unavailable
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::InvalidReply
    }
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn run<T>(cancel: &AtomicBool, seconds: u64, work: impl Future<Output = Result<T>>) -> Result<T> {
    check(cancel)?;
    let rt = Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    rt.block_on(async{
        let cancelled=async {while !cancel.load(Ordering::Acquire){sleep(Duration::from_millis(50)).await;}};
        tokio::select!{
            biased;
            _=cancelled=>Err(Error::Cancelled),
            result=timeout(Duration::from_secs(seconds),work)=>result.map_err(|_|Error::Unavailable)?
        }
    })
}

#[derive(Clone, Default)]
pub struct Accounts {
    pub labels: Vec<String>,
    pub selected: Option<usize>,
    pub signed_in: bool,
    pub can_sign_out: bool,
}

/// One instance per open panel, owned by that Windows user's desktop.
/// Blocking entry points are called only from background workers.
pub struct Provider {
    root: PathBuf,
    store: Mutex<vault::Store>,
    rotation: tokio::sync::Mutex<()>,
}

impl Provider {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            root: root.into(),
            store: Mutex::new(vault::load(root)?),
            rotation: tokio::sync::Mutex::new(()),
        })
    }
    pub fn accounts(&self) -> Accounts {
        self.store.lock().map(|s| s.accounts()).unwrap_or_default()
    }
    pub fn sign_in(
        &self,
        index: Option<usize>,
        return_text: &str,
        cancel: &AtomicBool,
    ) -> Result<()> {
        run(cancel, 600, async {
            let _guard = self.rotation.lock().await;
            let (host, previous) = {
                let mut store = self.store.lock().map_err(|_| Error::Unavailable)?;
                let previous = match index {
                    Some(index) => Some(store.profiles.get(index).ok_or(Error::SignIn)?.clone()),
                    None => None,
                };
                if store.host.is_empty() {
                    let mut next = store.clone();
                    next.host = format!("urn:uuid:{}", uuid::Uuid::new_v4());
                    next.save(&self.root)?;
                    *store = next;
                }
                (store.host.clone(), previous)
            };
            let profile = auth::sign_in(&host, previous.as_ref(), return_text, cancel).await?;
            check(cancel)?;
            let mut store = self.store.lock().map_err(|_| Error::Unavailable)?;
            store.replace(&self.root, profile)
        })
    }
    pub fn sign_out(&self) -> Result<()> {
        run(&AtomicBool::new(false), 50, async {
            let _guard = self.rotation.lock().await;
            let old = {
                let mut store = self.store.lock().map_err(|_| Error::Unavailable)?;
                let Some(old) = store.active().cloned() else {
                    return Ok(());
                };
                store.clear_active(&self.root, false)?;
                old
            };
            auth::revoke(&old).await
        })
    }

    async fn access(
        &self,
        client: &str,
        force: bool,
        cancel: &AtomicBool,
    ) -> Result<Zeroizing<String>> {
        let _guard = self.rotation.lock().await;
        check(cancel)?;
        let previous = {
            let store = self.store.lock().map_err(|_| Error::Unavailable)?;
            let profile = store
                .active()
                .filter(|p| p.client_id == client && !p.id_token.is_empty())
                .ok_or(Error::SignIn)?;
            if !profile.allowed() {
                return Err(Error::Restricted);
            }
            if !force
                && !profile.access_token.is_empty()
                && profile.expires > time::OffsetDateTime::now_utc().unix_timestamp() + 60
            {
                return Ok(Zeroizing::new(profile.access_token.clone()));
            }
            profile.clone()
        };
        let result = auth::refresh(&previous).await;
        let mut store = self.store.lock().map_err(|_| Error::Unavailable)?;
        match result {
            Ok(next) => {
                // Persist a rotated refresh token before observing cancellation.
                // A late reply cannot change the active account.
                if store.active().is_none_or(|p| p.client_id != client) {
                    return Err(Error::SignIn);
                }
                let access = Zeroizing::new(next.access_token.clone());
                store.replace(&self.root, next)?;
                check(cancel)?;
                Ok(access)
            }
            Err(error) => {
                if matches!(error, Error::SignIn | Error::Restricted) {
                    store.clear_active(&self.root, error == Error::Restricted)?;
                }
                Err(error)
            }
        }
    }

    pub fn ask(
        &self,
        question: &str,
        history: &[(String, String)],
        frame: rd_video::Frame,
        phone: bool,
        cancel: &AtomicBool,
    ) -> Result<String> {
        check(cancel)?;
        if question.trim().is_empty() || question.encode_utf16().count() > 4000 || history.len() > 3
        {
            return Err(Error::InvalidReply);
        }
        let client = self
            .store
            .lock()
            .map_err(|_| Error::Unavailable)?
            .active()
            .filter(|p| p.allowed() && !p.access_token.is_empty())
            .map(|p| p.client_id.clone())
            .ok_or(Error::SignIn)?;
        let jpeg = frame.jpeg_bounded(1600, 85)?;
        drop(frame);
        check(cancel)?;
        run(
            cancel,
            120,
            responses::ask(self, &client, question, history, jpeg, phone, cancel),
        )
    }
}

pub fn open_usage() -> Result<()> {
    auth::open_browser("https://chatgpt.com/settings/usage")
}
