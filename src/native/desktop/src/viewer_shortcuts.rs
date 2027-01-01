//! Route only shell-reserved shortcuts while the remote picture has focus.
//! Text, IME, local commands and ordinary keys stay in the window message loop.
use super::*;

pub(crate) struct ViewerShortcuts {
    hook: HHOOK,
    claimed: std::collections::HashSet<u16>,
}

fn reserved(vk: u16, alt: bool, ctrl: bool) -> bool {
    matches!(vk, VK_LWIN | VK_RWIN | VK_SNAPSHOT)
        || alt && matches!(vk, VK_TAB | VK_ESCAPE | VK_SPACE | VK_F4)
        // Shift travels through the normal key path, including Ctrl+Shift+Esc.
        || ctrl && vk == VK_ESCAPE
}

impl ViewerShortcuts {
    pub(crate) fn install() -> Option<Self> {
        let hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(route), GetModuleHandleW(null()), 0) };
        if hook.is_null() {
            return None;
        }
        Some(Self {
            hook,
            claimed: Default::default(),
        })
    }

    pub(crate) fn claim(&mut self, vk: u16, down: bool) -> bool {
        if !down {
            return self.claimed.remove(&vk);
        }
        let pressed = |key| unsafe { GetAsyncKeyState(key as i32) < 0 };
        if reserved(vk, pressed(VK_MENU), pressed(VK_CONTROL)) {
            self.claimed.insert(vk);
        }
        self.claimed.contains(&vk)
    }
}

impl Drop for ViewerShortcuts {
    fn drop(&mut self) {
        unsafe {
            UnhookWindowsHookEx(self.hook);
        }
    }
}

unsafe extern "system" fn route(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let next = || unsafe { CallNextHookEx(null_mut(), code, wp, lp) };
    if code != HC_ACTION as i32 || lp == 0 {
        return next();
    }
    let event = unsafe { &*(lp as *const KBDLLHOOKSTRUCT) };
    let vk = event.vkCode as u16;
    if event.flags & LLKHF_INJECTED != 0 || !reserved(vk, true, true) {
        return next();
    }
    let down = matches!(wp as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let extended = event.flags & LLKHF_EXTENDED != 0;
    let handled = STATE.with(|slot| {
        let Ok(mut state) = slot.try_borrow_mut() else {
            return false;
        };
        state
            .as_mut()
            .is_some_and(|app| app.shell_shortcut(vk, down, extended))
    });
    if handled { 1 } else { next() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_shell_shortcuts_leave_the_window_message_loop() {
        for vk in [VK_LWIN, VK_RWIN, VK_SNAPSHOT] {
            assert!(reserved(vk, false, false));
        }
        assert!(reserved(VK_SNAPSHOT, true, false));
        for vk in [VK_TAB, VK_F4, VK_ESCAPE, VK_SPACE] {
            assert!(!reserved(vk, false, false));
            assert!(reserved(vk, true, false));
        }
        assert!(reserved(VK_ESCAPE, false, true));
        for vk in [
            VK_A, VK_RETURN, VK_F12, VK_DELETE, VK_MENU, VK_SHIFT, VK_CONTROL,
        ] {
            assert!(!reserved(vk, true, true));
        }
    }
}
