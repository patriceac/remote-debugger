//! The desktop owns three current-user DPAPI files. Only an explicit start
//! creates an invitation. Synchronization and revocation always read it back.
use super::*;
use crate::relay::random;

fn invitation(path: &Path, replace: bool) -> io::Result<()> {
    use std::fmt::Write;

    let mut plain = Zeroizing::new(String::with_capacity(100));
    plain.push_str(r#"{"id":""#);
    for byte in random::<8>()? {
        write!(&mut plain, "{byte:02X}").unwrap();
    }
    plain.push_str(r#"","key":""#);
    let key = Zeroizing::new(random::<32>()?);
    for byte in key.iter() {
        write!(&mut plain, "{byte:02X}").unwrap();
    }
    plain.push_str(r#""}"#);
    // DPAPI reads but never mutates its input.
    let mut data = Zeroizing::new(std::mem::take(&mut *plain).into_bytes());
    publish(path, &mut data, replace)
}

impl Enrollment {
    pub(crate) fn desktop(root: &Path, start: Option<bool>) -> Result<Self, StartError> {
        use StartError::*;
        let mut session = 0;
        if !root.is_absolute()
            || root
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            || unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } == 0
            || session == 0
        {
            return Err(Invalid);
        }
        directory(root)?;
        // A broker registration always requires the separate SID-bound loader.
        if !absent(&root.join(FILES[0]))? {
            return Err(Invalid);
        }
        let settings = root.join(FILES[1]);
        if absent(&settings)? {
            for entry in fs::read_dir(root)? {
                let name = entry?.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with("removed-") && name.ends_with(".dpapi") {
                    return Err(Revoked);
                }
            }
            return Err(Missing);
        }
        let cert = root.join(FILES[2]);
        let saved = root.join(FILES[3]);
        let before = [stamp(&settings)?, stamp(&cert)?];
        let config: Internet =
            serde_json::from_slice(&unprotect(&settings)?).map_err(|_| Invalid)?;
        let (origin, marker) = config.checked(root)?;
        let identity = Arc::new(Identity::from_pfx(&unprotect(&cert)?).map_err(|_| Invalid)?);
        if let Some(resume) = start {
            let exists = !absent(&saved)?;
            if exists {
                stamp(&saved)?;
            }
            if !resume || !exists {
                invitation(&saved, exists)?;
            }
        }
        let stamps = snapshot(root, false)?;
        if stamps[1..3] != before {
            return Err(Invalid);
        }
        let (session, key) = invitation_parts(&unprotect(&saved)?)?;
        Self {
            name: computer_name()?,
            sharing_scope: config.sharing_scope(identity.fingerprint()),
            identity,
            session,
            key,
            group_id: config.group_id,
            origin,
            dir: root.into(),
            marker,
            stamps,
            registered_sid: None,
            revoked: AtomicBool::new(false),
        }
        .validated()
    }
}
