//! Explicit text sharing for the current authenticated viewer. No Windows
//! clipboard access, automatic dispatch, pre-connection copy, or saved text.
use super::{Desktop, Session, State, cancelled};
use crate::{denied, invalid, is_hex};
use serde_json::{Value, json};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_UTF16: usize = 512 * 1024;

#[derive(Clone)]
pub struct Clipboard(Arc<Binding>);

struct Binding {
    session: Session,
    stream: Uuid,
    desktop: Desktop,
    id: Zeroizing<String>,
    read: Mutex<i64>,
    sent: Mutex<i64>,
    closed: AtomicBool,
}

fn valid_text(text: &str) -> io::Result<()> {
    if text.contains('\0') || text.encode_utf16().count() > MAX_UTF16 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Clipboard sharing requires text of at most 1 MiB.",
        ));
    }
    Ok(())
}

fn eligible(state: &State, desktop: &Desktop) -> io::Result<()> {
    state.require_owner()?;
    desktop.require_tools()?;
    state.current(desktop)?;
    if state.desktop.borrow().report["clipboardAvailable"] != true {
        return Err(denied());
    }
    Ok(())
}

async fn guarded<T>(
    state: &State,
    desktop: &Desktop,
    stream: Uuid,
    cancel: &AtomicBool,
    operation: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    eligible(state, desktop)?;
    tokio::select! {
        biased;
        _=cancelled(cancel)=>Err(io::ErrorKind::Interrupted.into()),
        e=state.viewer.changed_stream(stream)=>Err(e),
        e=state.lost(desktop)=>Err(e),
        result=operation=>{
            let value=result?;
            eligible(state,desktop)?;
            if cancel.load(Ordering::Acquire){return Err(io::ErrorKind::Interrupted.into());}
            Ok(value)
        }
    }
}

impl Session {
    /// Establish a fresh remote sequence baseline only after the viewer has
    /// enabled sharing. The local listener should establish its own baseline
    /// on success and suppress events caused by applying a remote update.
    pub fn clipboard(&self, cancel: &AtomicBool) -> io::Result<Clipboard> {
        let state = self.state();
        let desktop = state.desktop.borrow().clone();
        let stream = state.viewer.stream_id()?;
        let mut reply = self.runtime.block_on(guarded(
            state,
            &desktop,
            stream,
            cancel,
            state.on_desktop(&desktop, "clipboard.begin", json!({}), 10),
        ))?;
        let Value::String(id) = reply["session"].take() else {
            return Err(denied());
        };
        if !is_hex(&id, 32) {
            return Err(invalid("Invalid clipboard session."));
        }
        Ok(Clipboard(Arc::new(Binding {
            session: self.clone(),
            desktop,
            stream,
            id: Zeroizing::new(id),
            read: Mutex::new(0),
            sent: Mutex::new(0),
            closed: AtomicBool::new(false),
        })))
    }
}

impl Clipboard {
    fn run<T>(
        &self,
        cancel: &AtomicBool,
        operation: impl Future<Output = io::Result<T>>,
    ) -> io::Result<T> {
        let b = &self.0;
        if b.closed.load(Ordering::Acquire) {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let result = b.session.runtime.block_on(async {
            tokio::select! {
                biased;
                _=cancelled(&b.closed)=>Err(io::ErrorKind::NotConnected.into()),
                result=guarded(b.session.state(),&b.desktop,b.stream,cancel,operation)=>result,
            }
        });
        if result.is_err() {
            b.closed.store(true, Ordering::Release);
        }
        result
    }

    /// Wait for one change made after the last acknowledged baseline. The
    /// ordinary receiver long poll returns None after about twenty seconds.
    pub fn read(&self, cancel: &AtomicBool) -> io::Result<Option<String>> {
        let b = &self.0;
        self.run(cancel, async {
            let mut last = b.read.lock().await;
            let mut response = b
                .session
                .state()
                .on_desktop(
                    &b.desktop,
                    "clipboard.read",
                    json!({"session":b.id.as_str(),"after":*last}),
                    30,
                )
                .await?;
            let Some(change) = response.get_mut("change") else {
                return Err(invalid("Missing clipboard change."));
            };
            if change.is_null() {
                return Ok(None);
            }
            let next = change["version"]
                .as_i64()
                .filter(|v| *v > *last)
                .ok_or_else(|| invalid("Invalid clipboard sequence."))?;
            let Value::String(text) = change["text"].take() else {
                return Err(invalid("Invalid clipboard text."));
            };
            valid_text(&text)?;
            *last = next;
            Ok(Some(text))
        })
    }

    /// Send only a new local user copy. A failed operation retires this
    /// baseline, so uncertain writes are never replayed into another desktop.
    pub fn write(&self, text: &str, cancel: &AtomicBool) -> io::Result<()> {
        valid_text(text)?;
        let b = &self.0;
        self.run(cancel, async {
            let mut last = b.sent.lock().await;
            let version = last.checked_add(1).ok_or_else(denied)?;
            let response = b
                .session
                .state()
                .on_desktop(
                    &b.desktop,
                    "clipboard.write",
                    json!({"session":b.id.as_str(),"version":version,"text":text}),
                    10,
                )
                .await?;
            if response["applied"] != true {
                return Err(denied());
            }
            *last = version;
            Ok(())
        })
    }

    pub fn close(&self) {
        self.0.closed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_limit_counts_utf16_units_and_rejects_embedded_terminators() {
        assert!(valid_text("A\n🙂").is_ok());
        assert!(valid_text("one\0two").is_err());
        assert!(valid_text(&"🙂".repeat(MAX_UTF16 / 2 + 1)).is_err());
    }
}
