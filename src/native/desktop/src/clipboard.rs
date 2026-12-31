//! Clipboard ownership stays on the Windows UI thread. Session baselines and
//! echo suppression are separate from explicit Copy/Paste in local text boxes.
use std::{io, ptr};
use windows_sys::Win32::{
    Foundation::*,
    System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT},
};
const LIMIT: usize = 512 * 1024;
struct Open;
impl Open {
    fn new(hwnd: HWND) -> io::Result<Self> {
        if hwnd.is_null() || unsafe { OpenClipboard(hwnd) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self)
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
pub fn read_text(hwnd: HWND) -> io::Result<String> {
    let _clipboard = Open::new(hwnd)?;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT as _) == 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        let handle = GetClipboardData(CF_UNICODETEXT as _);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let bytes = GlobalSize(handle);
        let count = (bytes / 2).min(LIMIT + 1);
        let text = GlobalLock(handle).cast::<u16>();
        if text.is_null() {
            return Err(io::Error::last_os_error());
        }
        let chars = std::slice::from_raw_parts(text, count);
        let result = chars
            .iter()
            .position(|&x| x == 0)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid or oversized clipboard text.",
                )
            })
            .and_then(|n| String::from_utf16(&chars[..n]).map_err(io::Error::other));
        GlobalUnlock(handle);
        result
    }
}
pub fn write_text(hwnd: HWND, text: &str) -> io::Result<()> {
    if text.contains('\0') || text.encode_utf16().count() > LIMIT {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let bytes = crate::draw::wide(text);
    let _clipboard = Open::new(hwnd)?;
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len() * 2);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let target = GlobalLock(handle).cast::<u16>();
        if target.is_null() {
            let err = io::Error::last_os_error();
            GlobalFree(handle);
            return Err(err);
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        GlobalUnlock(handle);
        if EmptyClipboard() == 0 || SetClipboardData(CF_UNICODETEXT as _, handle).is_null() {
            let err = io::Error::last_os_error();
            GlobalFree(handle);
            return Err(err);
        }
    }
    Ok(())
}

use crate::{App, Event, model::Page};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
#[derive(Default)]
pub struct Sharing {
    stop: Option<Arc<AtomicBool>>,
    epoch: u64,
    seq: Option<u32>,
    tx: Option<mpsc::SyncSender<String>>,
    retry: Option<Instant>,
}
impl Drop for Sharing {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Release);
        }
    }
}
pub enum Reply {
    Ready(mpsc::SyncSender<String>),
    Change(String),
    Stopped(Option<io::Error>),
}
impl App {
    fn share_allowed(&self) -> bool {
        !self.isolated
            && !self.view_only
            && self.view.page == Page::Screen
            && self.view.viewer.prefs.clipboard
            && self.view.viewer.clipboard
            && self.view.status.streaming
            && !self.view.status.ending
            && !self.minimized
            && !self.view.modal
            && !self.view.chat.open
            && self.local.hidden_since.is_none()
            && self.playback.as_ref().is_some_and(|p| {
                p.fresh()
                    && p.picture.as_ref().is_some_and(|pic| {
                        !pic.signed_out
                            && !pic.transition
                            && pic.generation == self.view.viewer.desktop
                    })
            })
    }
    pub fn pause_sharing(&mut self) {
        if let Some(flag) = self.sharing.stop.take() {
            flag.store(true, Ordering::Release);
            if self.sharing.seq.is_some() {
                unsafe {
                    RemoveClipboardFormatListener(self.hwnd);
                }
            }
            self.sharing.seq = None;
            self.sharing.tx = None;
            self.sharing.epoch = self.sharing.epoch.wrapping_add(1);
        }
    }
    pub fn sharing_tick(&mut self) {
        if !self.share_allowed() {
            self.pause_sharing();
            return;
        }
        if self.sharing.stop.is_some() || self.sharing.retry.is_some_and(|r| r > Instant::now()) {
            return;
        }
        let Some(p) = self.playback.as_ref() else {
            return;
        };
        let session = p.session.clone();
        let tx = self.tx.clone();
        let epoch = self.sharing.epoch;
        let cancel = Arc::new(AtomicBool::new(false));
        self.sharing.stop = Some(cancel.clone());
        thread::spawn(move || {
            let opened = session.clipboard(&cancel);
            let mut failure = None;
            if let Ok(clipboard) = opened {
                let (send, recv) = mpsc::sync_channel::<String>(1);
                let writer = clipboard.clone();
                let child = cancel.clone();
                let ui = tx.clone();
                thread::spawn(move || {
                    while let Ok(change) = recv.recv() {
                        if child.load(Ordering::Acquire) {
                            break;
                        }
                        if let Err(error) = writer.write(&change, &child) {
                            if !child.swap(true, Ordering::AcqRel) {
                                let _ =
                                    ui.send(Event::Clipboard(epoch, Reply::Stopped(Some(error))));
                            }
                            break;
                        }
                    }
                    writer.close();
                });
                if tx.send(Event::Clipboard(epoch, Reply::Ready(send))).is_ok() {
                    while !cancel.load(Ordering::Acquire) {
                        match clipboard.read(&cancel) {
                            Ok(Some(text)) => {
                                if tx
                                    .send(Event::Clipboard(epoch, Reply::Change(text)))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(None) => continue,
                            Err(error) => {
                                failure = Some(error);
                                break;
                            }
                        }
                    }
                }
                clipboard.close();
            } else {
                failure = opened.err();
            }
            // The first worker to stop owns the incident. Its partner only sees cancellation.
            if !cancel.swap(true, Ordering::AcqRel) {
                let _ = tx.send(Event::Clipboard(epoch, Reply::Stopped(failure)));
            }
        });
    }
    pub fn clipboard_reply(&mut self, epoch: u64, reply: Reply) {
        if epoch != self.sharing.epoch {
            return;
        }
        if !self.share_allowed() {
            self.pause_sharing();
            return;
        }
        match reply {
            Reply::Ready(sender) => {
                if unsafe { AddClipboardFormatListener(self.hwnd) } == 0 {
                    self.pause_sharing();
                    return;
                }
                // Never share data copied before this transport was ready.
                self.sharing.seq = Some(unsafe { GetClipboardSequenceNumber() });
                self.sharing.tx = Some(sender);
            }
            Reply::Change(text) => {
                if self.sharing.seq.is_some()
                    && self
                        .sharing
                        .stop
                        .as_ref()
                        .is_some_and(|s| !s.load(Ordering::Acquire))
                    && write_text(self.hwnd, &text).is_ok()
                {
                    self.sharing.seq = Some(unsafe { GetClipboardSequenceNumber() });
                }
            }
            Reply::Stopped(failure) => {
                if let Some(error) = failure {
                    self.report_event("clipboard_interrupted", Some(&error));
                }
                self.pause_sharing();
                self.sharing.retry = Some(Instant::now() + Duration::from_secs(2));
            }
        }
    }
    pub fn clipboard_changed(&mut self) {
        if !self.share_allowed() {
            self.pause_sharing();
            return;
        }
        let Some(seq) = self.sharing.seq.as_mut() else {
            return;
        };
        let next = unsafe { GetClipboardSequenceNumber() };
        if *seq == next || next == 0 {
            return;
        }
        *seq = next;
        if let Some(sender) = &self.sharing.tx
            && let Ok(text) = read_text(self.hwnd)
            && unsafe { GetClipboardSequenceNumber() } == next
            && sender.try_send(text).is_err()
        {
            // On overflow drop this binding, never replay a previous change.
            self.pause_sharing();
        }
    }
}
