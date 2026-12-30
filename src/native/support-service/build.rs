fn main() {
    winresource::WindowsResource::new()
        .set("ProductName", "RemoteDebugger")
        .set("FileDescription", "Remote Debugger")
        .set("OriginalFilename", "RemoteDebugger.Service.dll")
        .set("FileVersion", concat!(env!("CARGO_PKG_VERSION"), ".0"))
        .compile()
        .expect("compile support service resources");
}
