//! The broker must not park or declare the machine idle while either legacy
//! recovery record may be present. Only the local recovery owner can clear it.
use rd_update_job::{durable, storage::Paths};
use std::{io, path::Path};

pub(super) fn pending(paths: &Paths) -> bool {
    unresolved(&paths.state.join("power-operation.json"), Path::try_exists)
}

fn unresolved(path: &Path, exists: impl Fn(&Path) -> io::Result<bool>) -> bool {
    exists(path).unwrap_or(true) || exists(&durable::suffix(path, ".recovery")).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn either_record_or_an_unreadable_state_prevents_parking() {
        let path = Path::new("power-operation.json");
        assert!(!unresolved(path, |_| Ok(false)));
        assert!(unresolved(path, |p| Ok(p == path)));
        assert!(unresolved(path, |p| Ok(p != path)));
        assert!(unresolved(path, |_| Err(
            io::ErrorKind::PermissionDenied.into()
        )));
    }
}
