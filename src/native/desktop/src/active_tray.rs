//! The active receiver owns its own icon and a per-share stop signal. The
//! workspace can open details or end that exact share, never approve another.
use crate::{
    preferences::Language,
    tray::{NOTIFY, Tray},
};
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
use std::{
    cell::Cell,
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

#[derive(Default, Copy, Clone, PartialEq, Eq)]
pub enum TrayAction {
    #[default]
    None,
    View,
    End,
    Closed,
}

#[derive(Default)]
struct State {
    action: Cell<TrayAction>,
    reset: Cell<u32>,
    lost: Cell<bool>,
}

pub struct ActiveTray {
    hwnd: HWND,
    icon: Tray,
    title: String,
    state: Box<State>,
    signal: Option<rd_local_api::incoming::Notice>,
    _marker: Option<OwnedHandle>,
}

impl ActiveTray {
    pub fn show(language: Language, installed_session: bool) -> io::Result<Self> {
        // The hidden top-level window receives TaskbarCreated after Explorer
        // restarts. No activation or shell access is needed to show the icon.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut tray = Self {
            hwnd,
            icon: Tray::default(),
            title: format!("Remote Debugger — {}", language.text("SupportActive")),
            state: Box::default(),
            signal: None,
            _marker: None,
        };
        let data = std::ptr::from_ref(tray.state.as_ref()) as usize;
        if unsafe { SetWindowSubclass(hwnd, Some(procedure), 1, data) } == 0 {
            return Err(io::Error::last_os_error());
        }
        tray.install()?;
        // A separate profile gets its own visible stop UI, but cannot
        // advertise or signal a share in the installed user's workspace.
        if !installed_session {
            return Ok(tray);
        }
        tray.signal = rd_local_api::incoming::Notice::begin();
        let marker = unsafe {
            CreateMutexW(
                null(),
                0,
                w!(r"Local\RemoteDebugger.NativeTray.ActiveShare"),
            )
        };
        tray._marker = (!marker.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(marker) });
        Ok(tray)
    }
    fn install(&mut self) -> io::Result<()> {
        self.icon = Tray::default();
        self.icon.set(self.hwnd, true, &self.title);
        self.state.reset.set(self.icon.reset);
        if !self.icon.shown() {
            return Err(io::Error::other("Support tray unavailable."));
        }
        Ok(())
    }
    pub fn poll(&mut self) -> TrayAction {
        if self.signal.as_ref().is_some_and(|s| s.requested()) {
            return TrayAction::End;
        }
        if self.state.lost.replace(false) && self.install().is_err() {
            return TrayAction::Closed;
        }
        self.state.action.take()
    }
}
impl Drop for ActiveTray {
    fn drop(&mut self) {
        self.icon.set(self.hwnd, false, "");
        unsafe {
            RemoveWindowSubclass(self.hwnd, Some(procedure), 1);
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    // The stable Box is released only after the subclass has been detached.
    let state = unsafe { &*(data as *const State) };
    match msg {
        NOTIFY
            if matches!(
                lp as u32 & 0xffff,
                WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_CONTEXTMENU | NIN_SELECT | NIN_KEYSELECT
            ) =>
        {
            if state.action.get() == TrayAction::None {
                state.action.set(TrayAction::View);
            }
            0
        }
        WM_CLOSE | WM_ENDSESSION if msg == WM_CLOSE || wp != 0 => {
            crate::shutdown::observe(msg, wp, lp);
            state.action.set(TrayAction::Closed);
            0
        }
        id if id >= 0xc000 && state.reset.get() == id => {
            state.lost.set(true);
            0
        }
        _ => unsafe { DefSubclassProc(hwnd, msg, wp, lp) },
    }
}
