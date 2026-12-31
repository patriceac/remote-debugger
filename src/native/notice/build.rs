use std::{env, fs, path::PathBuf};

fn main() {
    let icon = "../assets/RemoteDebugger.ico";
    println!("cargo:rerun-if-changed={icon}");
    if env::var_os("CARGO_FEATURE_EMBEDDED").is_none() {
        winresource::WindowsResource::new()
            .set_icon(icon)
            .set("ProductName", "RemoteDebugger")
            .set("FileDescription", "Remote Debugger")
            .set("OriginalFilename", "RemoteDebugger.Notice.dll")
            .set("FileVersion", concat!(env!("CARGO_PKG_VERSION"), ".0"))
            .compile()
            .expect("compile Remote Debugger notice resources");
    }

    // Read the shared Windows translation tables. No extra
    // resource files or culture lookup are needed at run time.
    let mut table = String::new();
    for locale in ["", ".fr", ".es"] {
        let file = format!("../assets/Strings{locale}.resx");
        println!("cargo:rerun-if-changed={file}");
        let source = fs::read_to_string(file).unwrap();
        let doc = roxmltree::Document::parse(&source).unwrap();
        let strings = [
            "SupportConnectedNoticeTitle",
            "SupportConnectedNoticeBody",
            "CloseNotice",
            "ViewSession",
            "EndSupport",
            "ConsoleShareTitle",
            "ConsoleShareApproval",
            "ConsoleShareAllow",
            "ConsoleShareDecline",
        ]
        .map(|key| {
            doc.root_element()
                .children()
                .find(|n| n.has_tag_name("data") && n.attribute("name") == Some(key))
                .and_then(|n| n.children().find(|c| c.has_tag_name("value")))
                .and_then(|n| n.text())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| panic!("missing translation {key}"))
        });
        table.push_str(&format!("{strings:?},"));
    }
    let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("strings.rs");
    fs::write(path, format!("[{table}]")).unwrap();
}
