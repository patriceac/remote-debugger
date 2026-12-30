//! Consume signed software requests from the updater's private mailbox.
//! Only the fixed, verified interactive worker handles application packages.
use crate::{
    acl,
    pipe_io::stopped,
    startup::{ENROLLED, FEED, Probe, TRIAL},
    wts::{rd_console_identity, rd_console_locked},
};
use rd_update_job::{
    durable,
    mailbox::{self, ResultCode, Ticket},
};
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use time::OffsetDateTime;
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, HANDLE, WAIT_TIMEOUT},
    System::{Diagnostics::Debug::OutputDebugStringA, Threading::WaitForSingleObject},
};

type Worker = extern "system" fn(i32, *const u16, *const u8) -> i32;
const INTERRUPTED: i32 = 33;
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

fn allowed(read: Probe) -> bool {
    read(ENROLLED) == 1 && read(TRIAL) == 0 && read(FEED) == 0
}

fn publish(data: &Path, ticket: &Ticket, sid: &str, run: impl FnOnce() -> i32) -> io::Result<i32> {
    let path = data
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .join("software-ticket.json");
    let temp = data.join("dispatch.json");
    // Install a fresh protected DACL before the ticket leaves the private directory.
    durable::write(&temp, ticket)?;
    if let Err(error) = acl::set_reader(&temp, sid).and_then(|_| durable::replace(&temp, &path)) {
        let _ = durable::remove(&temp);
        return Err(error);
    }
    let exit = run();
    durable::remove(&path)?;
    match exit {
        -1 => Err(io::ErrorKind::Interrupted.into()),
        20..=33 => Ok(exit),
        _ => Ok(27), // SoftwareExit.Failed
    }
}

fn complete(
    product: &Path,
    data: &Path,
    ticket: &Ticket,
    deliver: impl FnOnce() -> io::Result<i32>,
) -> io::Result<()> {
    let install = ticket.phase == "install";
    let _lock = install.then(|| durable::update_lock(product)).transpose()?;
    let marker = data.join("software-installing.json");
    // An unknown installer outcome must never replay a third-party setup.
    // Solitaire can inspect its own selection after a service restart.
    let interrupted = install
        && ticket.order.package_id != "solitaire-collection"
        && mailbox::read::<Ticket>(&marker)?.is_some_and(|old| old.order.id == ticket.order.id);
    if install {
        durable::write(&marker, ticket)?;
    }
    let exit = if interrupted { INTERRUPTED } else { deliver()? };
    durable::write(
        &data.join("software-result.json"),
        &ResultCode {
            id: ticket.order.id.clone(),
            phase: ticket.phase.clone(),
            exit,
            at: OffsetDateTime::now_utc(),
            until: ticket.until,
        },
    )?;
    if install {
        durable::remove(&marker)?;
    }
    Ok(())
}

fn poll(product: &Path, stop: HANDLE, read: Probe, worker: Worker) -> io::Result<()> {
    if !allowed(read) {
        return Ok(());
    }
    let updater = product.join("Updater");
    let data = updater.join("Private");
    let Some(ticket) = mailbox::read::<Ticket>(&data.join("software-request.json"))? else {
        return Ok(());
    };
    if ticket.until <= OffsetDateTime::now_utc()
        || mailbox::read::<ResultCode>(&data.join("software-result.json"))?
            .is_some_and(|result| result.answers(&ticket))
    {
        return Ok(());
    }
    let target = durable::read(&updater.join("enrolled.txt"), 64)?;
    let target = str::from_utf8(&target).map_err(|_| io::ErrorKind::InvalidData)?;
    let mut session = 0;
    let mut console = [0; 256];
    // SAFETY: the session and full SID buffers remain writable throughout the query.
    if unsafe { rd_console_identity(&mut session, &mut console) } != 0
        || session <= 0
        || console[0] == 0
        || rd_console_locked(session) != 0
    {
        return Ok(());
    }
    let end = console
        .iter()
        .position(|&c| c == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    let sid = String::from_utf16(&console[..end]).map_err(|_| io::ErrorKind::InvalidData)?;
    let now = OffsetDateTime::now_utc();
    if !ticket.matches_session(target, &sid, now) {
        return Ok(());
    }
    ticket.order.verify(target, now)?;
    if stopped(stop) || !allowed(read) {
        return Ok(());
    }

    ACTIVE.store(true, Ordering::Release);
    let result = complete(product, &data, &ticket, || {
        publish(&data, &ticket, &sid, || {
            // The signed host rechecks the unlocked console immediately before launch.
            worker(session, console.as_ptr(), ticket.order.id.as_ptr())
        })
    });
    ACTIVE.store(false, Ordering::Release);
    result
}

/// # Safety
/// The installed service lends its stop event and synchronous callbacks until
/// return. The worker borrows a terminated SID and a verified 32-byte order ID.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_software_delivery(
    stop: HANDLE,
    read: Probe,
    worker: Worker,
) -> i32 {
    if stop.is_null() {
        return ERROR_INVALID_PARAMETER as i32;
    }
    let Ok(host) = std::env::current_exe() else {
        return ERROR_INVALID_PARAMETER as i32;
    };
    let Some(product) = host.parent().and_then(Path::parent) else {
        return ERROR_INVALID_PARAMETER as i32;
    };
    // Standby publishes console presence even when this broker is parked.
    while !stopped(stop) {
        // Lock contention, incomplete records and failed workers defer to the next tick.
        if let Err(error) = poll(product, stop, read, worker) {
            // Report the kind only. Paths, user identities and tickets stay private.
            let message = format!("Software dispatch deferred: {:?}\n\0", error.kind());
            unsafe {
                OutputDebugStringA(message.as_ptr());
            }
        }
        if unsafe { WaitForSingleObject(stop, 5000) } != WAIT_TIMEOUT {
            break;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn interrupted_install_keeps_its_claim_and_never_reruns_setup() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("delivery-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let data = root.join(r"Updater\Private");
        fs::create_dir_all(&data).unwrap();
        let marker = data.join("software-installing.json");
        let result = data.join("software-result.json");
        let mut ticket: Ticket = serde_json::from_value(serde_json::json!({
            "order":{"operation":"install","id":"a".repeat(32),"packageId":"app-test",
                "version":"1.0","target":"","account":"","actor":"","sha256":"",
                "issued":1,"expires":100,"signature":""},
            "phase":"install","until":"2026-01-01T12:01:30.1234567+00:00"
        }))
        .unwrap();
        let cancelled = complete(&root, &data, &ticket, || {
            assert!(marker.exists());
            assert!(durable::update_lock(&root).is_err());
            Err(io::ErrorKind::Interrupted.into())
        });
        assert!(cancelled.is_err() && marker.exists() && !result.exists());
        complete(&root, &data, &ticket, || panic!("replayed installer")).unwrap();
        let answer = mailbox::read::<ResultCode>(&result).unwrap().unwrap();
        assert!(answer.answers(&ticket) && answer.exit == INTERRUPTED && !marker.exists());
        ticket.order.package_id = "solitaire-collection".into();
        durable::write(&marker, &ticket).unwrap();
        complete(&root, &data, &ticket, || Ok(22)).unwrap();
        assert_eq!(
            mailbox::read::<ResultCode>(&result).unwrap().unwrap().exit,
            22
        );
        assert_eq!(root.parent(), Some(base.as_path()));
        fs::remove_dir_all(root).unwrap();
    }
}
