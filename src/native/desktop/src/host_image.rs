//! The installed support broker has a paired signed image. Only that exact,
//! pinned product build may handle provisioning or platform-specific commands.
//! Never resolve it from PATH, the working directory, or a request parameter.
use rd_local_api::product;
use std::{fs::File, io, path::PathBuf};
pub struct Installed {
    pub path: PathBuf,
    _image: File,
}
impl Installed {
    pub fn open() -> io::Result<Self> {
        let directory = product()?;
        let path = directory.join("RemoteDebugger.exe");
        let publisher = option_env!("RD_PUBLISHER_PIN").ok_or(io::ErrorKind::Unsupported)?;
        let manifest = rd_update_job::pin_file(&directory.join("build-info.json"))?;
        if manifest.metadata()?.len() > 65536 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let meta: serde_json::Value = serde_json::from_reader(manifest)?;
        let pin = meta["executableSha256"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidData)?;
        // The signed broker embeds the pinned tray, which pins this desktop.
        // Derive the paired image value from the admin-only installation, then
        // authenticate its product, role and publisher independently.
        let image = rd_update_job::pin_file(&path)?;
        if meta["localTrial"] != true
            || meta["version"] != env!("CARGO_PKG_VERSION")
            || !rd_update_job::Product::verify(&path, env!("CARGO_PKG_VERSION"), pin, publisher)?
                .standby
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The installed support build changed.",
            ));
        }
        Ok(Self {
            path,
            _image: image,
        })
    }
}
