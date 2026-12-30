use std::{env, fs, path::PathBuf};

fn compile_tray_icon(original: &str, output: &std::path::Path) -> std::io::Result<()> {
    // Pre-encode the small icon sizes as DIBs. This avoids starting Windows'
    // PNG codecs for the lifetime of the notification icon. Keep artwork exact.
    let icons = ico::IconDir::read(fs::File::open(original)?)?;
    let mut group = ico::IconDir::new(icons.resource_type());
    for entry in icons.entries() {
        let compiled = if entry.width() <= 64 && entry.is_png() {
            let frame = entry.decode()?;
            let dib = ico::IconDirEntry::encode_as_bmp(&frame)?;
            assert!(
                frame.rgba_data() == dib.decode()?.rgba_data(),
                "tray icon pixels changed"
            );
            dib
        } else {
            entry.clone()
        };
        group.add_entry(compiled);
    }
    group.write(fs::File::create(output)?)
}

fn main() {
    let icon = "../../RemoteDebugger/Assets/RemoteDebugger.ico";
    let manifest = "../../RemoteDebugger/app.manifest";
    println!("cargo:rerun-if-changed={icon}");
    println!("cargo:rerun-if-changed={manifest}");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let tray = out.join("tray.ico");
    compile_tray_icon(icon, &tray).expect("compile tray icon");
    winresource::WindowsResource::new()
        .set_icon(tray.to_str().unwrap())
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
    fs::write(out.join("labels.rs"), format!("{labels:?}")).unwrap();
}
