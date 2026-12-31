use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=RD_UPDATER_JOB");
    let hash = match env::var_os("RD_UPDATER_JOB") {
        Some(path) => {
            let path = PathBuf::from(path);
            assert!(
                path.is_absolute(),
                "RD_UPDATER_JOB must be an absolute path"
            );
            println!("cargo:rerun-if-changed={}", path.display());
            format!(
                "{:X}",
                Sha256::digest(fs::read(path).expect("signed update job"))
            )
        }
        None if env::var("PROFILE").unwrap() == "release" => panic!(
            "Set RD_UPDATER_JOB to the signed RemoteDebugger.UpdateJob.exe before building a release"
        ),
        None => String::new(), // Unpinned debug tests cannot start the service.
    };
    println!("cargo:rustc-env=JOB_SHA256={hash}");
    winresource::WindowsResource::new()
        .set("FileDescription", "Remote Debugger Updater")
        .set("ProductName", "RemoteDebugger.Updater")
        .set("OriginalFilename", "RemoteDebugger.Updater.dll")
        .set("FileVersion", concat!(env!("CARGO_PKG_VERSION"), ".0"))
        .compile()
        .expect("compile updater version resource");
}
