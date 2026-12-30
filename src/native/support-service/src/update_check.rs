//! Single-use, local update checks. Only the installed console application can
//! relay a proof. The signed host supplies the authority and a fixed SCM action.
use crate::{
    broker::{exact, listen_single, reply, stopped},
    peer::Peer,
    wire::MAX_FRAME,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::{
    ecdsa::{Signature, VerifyingKey, signature::Verifier},
    pkcs8::DecodePublicKey,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    ffi::OsString,
    fs::File,
    io::Read,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    path::PathBuf,
    ptr, slice,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, HANDLE},
        Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    },
    core::w,
};

// Zero means the check was requested, a positive length describes an error,
// and a negative result closes the pipe without sending an answer.
type Trigger = extern "system" fn(*mut u8, i32) -> i32;

#[derive(Deserialize)]
struct Proof {
    proof: String,
    binary: String,
}

fn authorized(key: &VerifyingKey, nonce: &str, target: &str, body: &[u8]) -> Option<()> {
    let Proof { proof, binary } = serde_json::from_slice(body).ok()?;
    if proof.len() > 256
        || [nonce, target, &binary]
            .iter()
            .any(|s| s.len() != 64 || !s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    let message = format!(
        "RemoteDebugger.UpdateAdmin.v1|{}|{}|updater.checkNow|{}",
        nonce.to_ascii_uppercase(),
        target.to_ascii_uppercase(),
        binary.to_ascii_uppercase()
    );
    let signature = Signature::from_slice(&STANDARD.decode(proof).ok()?).ok()?;
    key.verify(message.as_bytes(), &signature).ok()
}

fn challenge() -> Option<String> {
    let mut bytes = [0; 32];
    let status = unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    (status == 0).then(|| bytes.iter().map(|b| format!("{b:02X}")).collect())
}

fn exchange(
    pipe: HANDLE,
    stop: HANDLE,
    deadline: Instant,
    key: &VerifyingKey,
    enrolled: impl FnOnce() -> Option<String>,
    current: impl FnOnce() -> bool,
    trigger: Trigger,
) -> Option<()> {
    let send = |body: &[u8]| {
        let left = deadline.checked_duration_since(Instant::now())?.as_millis() as u32;
        (!stopped(stop) && reply(pipe, stop, body, left)).then_some(())
    };
    let nonce = challenge()?;
    send(&serde_json::to_vec(&nonce).ok()?)?;
    let mut header = [0; 4];
    exact(pipe, stop, deadline, &mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if !(1..=MAX_FRAME).contains(&len) {
        return None;
    }
    let mut body = vec![0; len];
    exact(pipe, stop, deadline, &mut body)?;
    authorized(key, &nonce, &enrolled()?, &body)?;
    if !current() || stopped(stop) || Instant::now() >= deadline {
        return None;
    }

    let mut error = [0u8; 1024];
    let size = trigger(error.as_mut_ptr(), error.len() as i32);
    let response = if size == 0 {
        json!({"id":nonce,"ok":true,"data":{"requested":true},"error":null,"message":null,"keepAlive":false})
    } else {
        let message = str::from_utf8(error.get(..usize::try_from(size).ok()?)?).ok()?;
        json!({"id":nonce,"ok":false,"data":null,"error":"update_unavailable","message":message,"keepAlive":false})
    };
    send(&serde_json::to_vec(&response).ok()?)
}

/// # Safety
/// The installed service owns the descriptor, event, application path, DER
/// public key and synchronous callback for the full lifetime of the listener.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_update_check_listen(
    sd: *mut std::ffi::c_void,
    stop: HANDLE,
    app: *const u16,
    chars: i32,
    authority: *const u8,
    size: i32,
    trigger: Trigger,
) -> i32 {
    let invalid = ERROR_INVALID_PARAMETER as i32;
    if app.is_null()
        || !(1..=32768).contains(&chars)
        || authority.is_null()
        || !(1..=256).contains(&size)
    {
        return invalid;
    }
    let application = unsafe { slice::from_raw_parts(app, chars as usize) };
    let der = unsafe { slice::from_raw_parts(authority, size as usize) };
    let Ok(key) = VerifyingKey::from_public_key_der(der) else {
        return invalid;
    };
    let path = PathBuf::from(OsString::from_wide(application));
    let Some(root) = path.parent() else {
        return invalid;
    };
    let enrolled = root.join(r"Updater\enrolled.txt");
    listen_single(
        w!(r"\\.\pipe\RemoteDebugger.UpdateCheck.v1"),
        sd,
        stop,
        500,
        |pipe| {
            let deadline = Instant::now() + Duration::from_secs(10);
            let Some(peer) = Peer::verify(pipe).filter(|p| p.at_console(application)) else {
                return Some(());
            };
            exchange(
                pipe.as_raw_handle(),
                stop,
                deadline,
                &key,
                || {
                    // Re-read the current enrollment after the challenge, including on renewal.
                    let mut value = String::new();
                    File::open(&enrolled)
                        .ok()?
                        .take(68)
                        .read_to_string(&mut value)
                        .ok()?;
                    Some(value.trim_start_matches('\u{feff}').to_owned())
                },
                || {
                    Peer::verify(pipe)
                        .is_some_and(|p| peer.same_process(&p) && peer.at_console(application))
                },
                trigger,
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{SigningKey, signature::Signer};
    use std::{
        io::Write,
        os::windows::io::{FromRawHandle, OwnedHandle},
        sync::atomic::{AtomicUsize, Ordering},
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
        },
        System::{
            Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS},
            Threading::CreateEventW,
        },
    };

    #[test]
    fn managed_proof_is_bound_to_challenge_enrollment_and_binary() {
        // UpdateAdminProof.Sign with a disposable .NET P-256 key and lowercase IDs.
        let der = STANDARD.decode("MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEjytXp+cwm/REyIFxW3WfGQo2ohrfGIR4hGxy3NLglGCwEOALsIiBR7Vv+a9NHxE8oKBTzD/sZugNeMoRP2hp5A==").unwrap();
        let key = VerifyingKey::from_public_key_der(&der).unwrap();
        let proof = "5Jt8maDSvHsbLqkhMwI5Js4Zz5vE3qmLlFLuWyXw3RfVPl31srjxe5b7rYZtbdjHZmsS5VvsGTrBKAp4ncoNkQ==";
        let valid = |n: &str, t: &str, b: &str| {
            let frame = json!({"proof":proof, "binary":b.repeat(64)}).to_string();
            authorized(&key, &n.repeat(64), &t.repeat(64), frame.as_bytes()).is_some()
        };
        assert!(valid("A", "b", "c"));
        assert!(!valid("D", "b", "c"));
        assert!(!valid("A", "d", "c"));
        assert!(!valid("A", "b", "d"));
    }

    #[test]
    fn pipe_checks_console_again_before_issuing_a_single_request() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn request(_: *mut u8, _: i32) -> i32 {
            CALLS.fetch_add(1, Ordering::SeqCst);
            0
        }
        let signer = SigningKey::from_slice(&[7; 32]).unwrap();
        let key = signer.verifying_key();
        for current in [false, true] {
            let name = format!(r"\\.\pipe\rd-unit-check-{}", challenge().unwrap());
            let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
            let raw = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    0,
                    0,
                    0,
                    ptr::null(),
                )
            };
            assert_ne!(raw, INVALID_HANDLE_VALUE);
            let server = unsafe { OwnedHandle::from_raw_handle(raw) };
            let mut client = File::options().read(true).write(true).open(name).unwrap();
            let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            assert!(!event.is_null());
            let stop = unsafe { OwnedHandle::from_raw_handle(event) };
            std::thread::scope(|scope| {
                let task = scope.spawn(move || {
                    exchange(
                        server.as_raw_handle(),
                        stop.as_raw_handle(),
                        Instant::now() + Duration::from_secs(3),
                        key,
                        || Some("B".repeat(64)),
                        || current,
                        request,
                    )
                });
                let read = |client: &mut File| {
                    let mut header = [0; 4];
                    client.read_exact(&mut header).unwrap();
                    let mut body = vec![0; u32::from_be_bytes(header) as usize];
                    client.read_exact(&mut body).unwrap();
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap()
                };
                let challenge = read(&mut client);
                let nonce = challenge.as_str().unwrap();
                let binary = "C".repeat(64);
                let msg = format!(
                    "RemoteDebugger.UpdateAdmin.v1|{nonce}|{}|updater.checkNow|{binary}",
                    "B".repeat(64)
                );
                let signature: Signature = signer.sign(msg.as_bytes());
                let payload =
                    json!({"proof":STANDARD.encode(signature.to_bytes()),"binary":binary})
                        .to_string();
                client
                    .write_all(&(payload.len() as u32).to_be_bytes())
                    .unwrap();
                client.write_all(payload.as_bytes()).unwrap();
                if current {
                    assert_eq!(
                        read(&mut client),
                        json!({"id":nonce,"ok":true,"data":{"requested":true},"error":null,"message":null,"keepAlive":false})
                    );
                }
                assert_eq!(task.join().unwrap().is_some(), current);
                assert_eq!(CALLS.load(Ordering::SeqCst), usize::from(current));
            });
        }
    }
}
