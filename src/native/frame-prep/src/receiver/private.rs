//! Resolve the same machine-wide trial marker from desktop and service hosts.
//! The receiver crate owns the profile, invitations and authenticated sockets.
use rd_update_job::storage::Paths;
use std::{
    io,
    ops::Deref,
    path::{Path, PathBuf},
};

pub(crate) struct Profile(rd_receiver::Profile);

fn trial_marker() -> io::Result<PathBuf> {
    Ok(Paths::system()?.support.join("pending-update.json"))
}

impl Profile {
    pub(crate) fn load(root: &Path) -> io::Result<Option<Self>> {
        Ok(rd_receiver::Profile::desktop(root, None, trial_marker()?)?.map(Self))
    }

    pub(crate) fn start(root: &Path, resume: bool) -> io::Result<Option<Self>> {
        Ok(rd_receiver::Profile::desktop(root, Some(resume), trial_marker()?)?.map(Self))
    }

    pub(crate) fn machine(root: &Path, registered_sid: &str) -> io::Result<Self> {
        rd_receiver::Profile::machine(root, registered_sid, trial_marker()?).map(Self)
    }
}

impl Deref for Profile {
    type Target = rd_receiver::Profile;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
