fn main() {
    winresource::WindowsResource::new()
        .set("FileDescription", "Remote Debugger Update Job")
        .set("ProductName", "RemoteDebugger.Updater")
        .set("OriginalFilename", "RemoteDebugger.Updater.dll")
        .set("FileVersion", concat!(env!("CARGO_PKG_VERSION"), ".0"))
        .compile_for("rd-update-job")
        .expect("compile signed update job version resource");
}
