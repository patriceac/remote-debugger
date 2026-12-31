//! Consume signed software requests from the updater's private mailbox.
//! Only the fixed, verified interactive worker handles application packages.
use crate::{
    acl,
    pipe_io::stopped,
    startup::{APPLICATION_ACCESS, ENROLLED, Effect, FEED, Probe, TRIAL},
    wts::{rd_console_identity, rd_console_locked},
};
use rd_update_job::{
    durable,
    mailbox::{self, ResultCode, SoftwareExit, Ticket},
};
use std::{
    io,
    os::windows::io::AsRawHandle,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use time::OffsetDateTime;
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_NO_TOKEN, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        Diagnostics::Debug::OutputDebugStringA,
        Threading::{GetExitCodeProcess, WaitForMultipleObjects, WaitForSingleObject},
    },
};

const INTERRUPTED: i32 = SoftwareExit::Interrupted as i32;
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

fn allowed(read: Probe) -> bool {
    read(ENROLLED) == 1 && read(TRIAL) == 0 && read(FEED) == 0
}

fn publish(
    data: &Path,
    ticket: &Ticket,
    sid: &str,
    run: impl FnOnce() -> io::Result<i32>,
) -> io::Result<i32> {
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
    exit
}

fn worker_result(exit: u32) -> i32 {
    if (SoftwareExit::Prepared as u32..=SoftwareExit::Interrupted as u32).contains(&exit) {
        exit as i32
    } else {
        SoftwareExit::Failed as i32
    }
}

fn deliver(
    product: &Path,
    pin: &str,
    session: i32,
    sid: &str,
    order: &str,
    stop: HANDLE,
    execute: Effect,
) -> io::Result<i32> {
    let app = product.join("RemoteDebugger.exe");
    durable::safe(&app)?;
    // Keep the installed image pinned across ACL repair, signature and product
    // verification, launch and wait. No executable path comes from the order.
    let _image = rd_update_job::pin_file(&app)?;
    if execute(APPLICATION_ACCESS) != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let identity = rd_update_job::SignedImageIdentity::inspect(&app, pin)?;
    if identity.product != "RemoteDebugger" || identity.original != "RemoteDebugger.dll" {
        return Ok(SoftwareExit::InvalidPackage as i32);
    }
    if stopped(stop) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let worker = match crate::service_launch::software_worker(session, sid, order) {
        Ok(handle) => handle,
        Err(e) => {
            return match e.raw_os_error().map(|n| n as u32) {
                Some(ERROR_NO_TOKEN) => Ok(SoftwareExit::NoUser as i32),
                Some(ERROR_ACCESS_DENIED) => Ok(SoftwareExit::Elevated as i32),
                _ => Err(e),
            };
        }
    };
    // Observe the actual process, never a later occupant of its PID. An
    // interrupted wait leaves the install claim intact for recovery.
    let handles = [stop, worker.as_raw_handle()];
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 15 * 60 * 1000) } {
        WAIT_OBJECT_0 => Err(io::ErrorKind::Interrupted.into()),
        WAIT_TIMEOUT => Ok(INTERRUPTED),
        result if result == WAIT_OBJECT_0 + 1 => {
            let mut exit = 0;
            if unsafe { GetExitCodeProcess(worker.as_raw_handle(), &mut exit) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(worker_result(exit))
        }
        _ => Err(io::Error::last_os_error()),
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

fn poll(product: &Path, stop: HANDLE, pin: &str, read: Probe, execute: Effect) -> io::Result<()> {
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
            deliver(product, pin, session, &sid, &ticket.order.id, stop, execute)
        })
    });
    ACTIVE.store(false, Ordering::Release);
    result
}

pub(super) fn listen(product: &Path, stop: HANDLE, pin: &str, read: Probe, execute: Effect) {
    // Standby publishes console presence even when this broker is parked.
    while !stopped(stop) {
        // Lock contention, incomplete records and failed workers defer to the next tick.
        if let Err(error) = poll(product, stop, pin, read, execute) {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_known_software_results_are_published() {
        for value in [19, 34, u32::MAX] {
            assert_eq!(worker_result(value), SoftwareExit::Failed as i32);
        }
        for value in 20..=33 {
            assert_eq!(worker_result(value), value as i32);
        }
    }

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
