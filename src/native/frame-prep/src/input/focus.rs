//! Restore the shell only when the foreground is a tiny placeholder.
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{CloseHandle, RECT},
    Security::*,
    System::Threading::*,
    UI::WindowsAndMessaging::*,
};

fn placeholder(r: RECT, [x, y]: [i32; 2]) -> bool {
    (1..=4).contains(&r.right.saturating_sub(r.left))
        && (1..=4).contains(&r.bottom.saturating_sub(r.top))
        && !((r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y))
}

// The mouse thread never impersonates the caller. A SYSTEM helper must
// never change shell focus, even if an interactive user is signed in.
fn authenticated_user() -> bool {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut user = [0usize; 32];
        let mut used = 0;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut used,
        );
        CloseHandle(token);
        if ok == 0
            || IsWellKnownSid(
                (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
                WinLocalSystemSid,
            ) != 0
        {
            return false;
        }
        let mut sid = [0u32; 20];
        let mut size = size_of_val(&sid) as u32;
        let mut member = 0;
        CreateWellKnownSid(
            WinAuthenticatedUserSid,
            null_mut(),
            sid.as_mut_ptr().cast(),
            &mut size,
        ) != 0
            && CheckTokenMembership(null_mut(), sid.as_mut_ptr().cast(), &mut member) != 0
            && member != 0
    }
}

pub(super) fn restore_for_click(point: [i32; 2]) {
    unsafe {
        let fg = GetForegroundWindow();
        let mut r = RECT::default();
        if fg.is_null()
            || GetWindowRect(fg, &mut r) == 0
            || !placeholder(r, point)
            || !authenticated_user()
            || !super::shared::on_user_desktop()
        {
            return;
        }
        let shell = GetShellWindow();
        if !shell.is_null() && shell != fg && GetForegroundWindow() == fg {
            SetForegroundWindow(shell);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_tiny_helper_outside_the_click_is_a_placeholder() {
        let r = RECT {
            left: -5,
            top: 0,
            right: -1,
            bottom: 3,
        };
        assert!(placeholder(r, [0, 0]));
        assert!(!placeholder(r, [-5, 0]));
        assert!(!placeholder(RECT { bottom: 80, ..r }, [0, 0]));
        assert!(!placeholder(RECT::default(), [0, 0]));
    }
}
