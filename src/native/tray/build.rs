use std::{env, fs, path::PathBuf};

fn main() {
    let icon = "../../RemoteDebugger/Assets/RemoteDebugger.ico";
    let manifest = "../../RemoteDebugger/app.manifest";
    println!("cargo:rerun-if-changed={icon}");
    println!("cargo:rerun-if-changed={manifest}");
    winresource::WindowsResource::new()
        .set_icon(icon)
        .set_manifest_file(manifest)
        .set("ProductName", "Remote Debugger")
        .set("FileDescription", "Remote Debugger Tray")
        .set("OriginalFilename", "RemoteDebugger.Tray.exe")
        .compile()
        .expect("compile tray resources");

    // Keep the idle menu in sync with the existing desktop translations.
    let labels = ["", ".fr", ".es"].map(|suffix| {
        let file = format!("../../RemoteDebugger.Core/Localization/Strings{suffix}.resx");
        println!("cargo:rerun-if-changed={file}");
        let xml = fs::read_to_string(file).unwrap();
        ["Open", "EndSupport", "Quit"].map(|key| {
            let (_, entry) = xml.split_once(&format!("<data name=\"{key}\"")).unwrap();
            let (entry, _) = entry.split_once("</data>").unwrap();
            let (_, value) = entry.split_once("<value>").unwrap();
            value.split_once("</value>").unwrap().0.to_owned()
        })
    });
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("labels.rs"), format!("{labels:?}")).unwrap();
}
