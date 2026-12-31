use std::{collections::BTreeMap, env, fs, path::PathBuf};

fn main() {
    let icon = "../../RemoteDebugger/Assets/RemoteDebugger.ico";
    let manifest = "../../RemoteDebugger/app.manifest";
    for file in [icon, manifest] {
        println!("cargo:rerun-if-changed={file}");
    }
    // The host DLL supplies its own version resources.
    if env::var_os("CARGO_FEATURE_EMBEDDED").is_none() {
        winresource::WindowsResource::new()
            .set_icon(icon)
            .set_manifest_file(manifest)
            .set("ProductName", "RemoteDebugger")
            .set("FileDescription", "Remote Debugger")
            .set("OriginalFilename", "RemoteDebugger.Desktop.exe")
            .compile()
            .expect("compile desktop resources");
    }

    // Consume the same translations as the packaged Windows product. RESX is
    // parsed at build time only. The output is a static sorted table.
    let mut strings: BTreeMap<String, [String; 3]> = BTreeMap::new();
    for (column, suffix) in ["", ".fr", ".es"].into_iter().enumerate() {
        let path = format!("../../RemoteDebugger.Core/Localization/Strings{suffix}.resx");
        println!("cargo:rerun-if-changed={path}");
        let xml = fs::read_to_string(path).unwrap();
        let doc = roxmltree::Document::parse(&xml).unwrap();
        for entry in doc
            .root_element()
            .children()
            .filter(|n| n.has_tag_name("data"))
        {
            let key = entry.attribute("name").unwrap();
            let text = entry
                .children()
                .find(|n| n.has_tag_name("value"))
                .and_then(|n| n.text())
                .unwrap_or("");
            let row = strings.entry(key.to_owned()).or_default();
            row[column] = text.into();
        }
    }
    let table = strings
        .into_iter()
        .map(|(key, labels)| format!("({key:?},{labels:?}),\n"))
        .collect::<String>();
    let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("strings.rs");
    fs::write(path, format!("&[\n{table}]")).unwrap();
}
