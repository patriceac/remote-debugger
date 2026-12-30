//! Route a second local End button to the same UI-thread handler as the
//! active notice. There is no operation to start sharing or change access.
use rd_local_api::incoming::Notice;
use std::cell::RefCell;

thread_local! {
    static TRAY: RefCell<Option<Notice>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_share_begin() -> u64 {
    TRAY.with_borrow_mut(|current| {
        if current.is_some() {
            return 0;
        }
        *current = Notice::begin();
        current.as_ref().map_or(0, Notice::id)
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_share_poll(id: u64) -> u32 {
    TRAY.with_borrow(|current| {
        u32::from(
            current
                .as_ref()
                .is_some_and(|s| s.id() == id && s.requested()),
        )
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_share_close(id: u64) {
    crate::watch::stop(id, true);
    TRAY.with_borrow_mut(|current| {
        if current.as_ref().is_some_and(|s| s.id() == id) {
            *current = None;
        }
    })
}
