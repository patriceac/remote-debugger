use std::{env, path::PathBuf};
include!("payload.rs");

fn variable(name: &str) -> String {
    println!("cargo:rerun-if-env-changed={name}");
    env::var(name).unwrap_or_default()
}

fn main() {
    let icon = "../assets/RemoteDebugger.ico";
    let manifest = "../assets/app.manifest";
    for file in ["build.rs", "payload.rs", icon, manifest] {
        println!("cargo:rerun-if-changed={file}");
    }
    let version = env!("CARGO_PKG_VERSION");
    let commit = variable("RD_SOURCE_COMMIT");
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(icon)
        .set_manifest_file(manifest)
        .set("ProductName", "RemoteDebugger")
        .set("FileDescription", "RemoteDebugger")
        // The installed update verifier authenticates this exact product role.
        .set("OriginalFilename", "RemoteDebugger.dll")
        .set("FileVersion", &format!("{version}.0"))
        .set("ProductVersion", &format!("{version}+{commit}"))
        .set("Comments", "RemoteDebugger.Windows.standby-v1");
    if env::var_os("CARGO_FEATURE_PACKAGED").is_some() {
        assert!(commit.len() == 40 && commit.bytes().all(|c| c.is_ascii_hexdigit()));
        let native = PathBuf::from(variable("RD_NATIVE_DIR"));
        let companions = PathBuf::from(variable("RD_PAYLOAD_DIR"));
        assert!(native.is_absolute() && companions.is_absolute());
        for (index, &name) in PAYLOAD.iter().enumerate() {
            let path = match name {
                "RemoteDebugger.Desktop.trial.json" => native.join("trial.json"),
                "RemoteDebugger.Updater.exe"
                | "RemoteDebugger.UpdateJob.exe"
                | "RemoteDebugger.Standby.exe"
                | "RemoteDebugger.Tray.exe" => companions.join(name),
                _ => native.join(name),
            };
            assert!(path.is_file(), "Missing signed payload {}", path.display());
            let file = path
                .to_str()
                .expect("Invalid build path")
                .replace('\\', "/");
            assert!(!file.contains(['"', '\r', '\n']));
            println!("cargo:rerun-if-changed={file}");
            resource.append_rc_content(&format!("\n{} RCDATA \"{file}\"\n", BASE_ID + index));
        }
    }
    resource
        .compile()
        .expect("compile Remote Debugger application resources");
}
