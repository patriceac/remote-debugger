use std::{collections::BTreeMap, env, fs, path::PathBuf};

fn main() {
    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        winresource::WindowsResource::new()
            .set("ProductName", "RemoteDebugger")
            .set("FileDescription", "Remote Debugger")
            .set("OriginalFilename", "RemoteDebugger.FramePrep.dll")
            .set("FileVersion", concat!(env!("CARGO_PKG_VERSION"), ".0"))
            .compile()
            .expect("compile Remote Debugger frame preparation resources");
        maintenance_strings();
    }
}

// Use the same localized maintenance text as the signed desktop host.
fn maintenance_strings() {
    let mut strings = BTreeMap::<String, Vec<String>>::new();
    for locale in ["", ".fr", ".es"] {
        let file = format!("../../RemoteDebugger.Core/Localization/Strings{locale}.resx");
        println!("cargo:rerun-if-changed={file}");
        let xml = fs::read_to_string(file).unwrap();
        let doc = roxmltree::Document::parse(&xml).unwrap();
        for node in doc
            .root_element()
            .children()
            .filter(|n| n.has_tag_name("data"))
        {
            let key = node.attribute("name").unwrap();
            if key.starts_with("Maint")
                || matches!(
                    key,
                    "Action" | "Application" | "Cancel" | "Close" | "Loading"
                )
            {
                let value = node
                    .children()
                    .find(|n| n.has_tag_name("value"))
                    .and_then(|n| n.text())
                    .expect("missing maintenance text");
                strings
                    .entry(key.to_owned())
                    .or_default()
                    .push(value.to_owned());
            }
        }
    }
    let mut table = String::from("&[");
    for (key, values) in strings {
        assert_eq!(values.len(), 3, "missing maintenance translation for {key}");
        table.push_str(&format!("({key:?},{values:?}),\n"));
    }
    table.push(']');
    let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("maintenance_strings.rs");
    fs::write(path, table).unwrap();
}
