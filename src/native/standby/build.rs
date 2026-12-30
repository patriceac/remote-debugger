fn main() {
    winresource::WindowsResource::new()
        .set("ProductName", "Remote Debugger")
        .set(
            "FileDescription",
            "Remote Debugger background support service",
        )
        .set("OriginalFilename", "RemoteDebugger.Standby.exe")
        .set("InternalName", "RemoteDebugger.Standby")
        .compile()
        .expect("Windows resource compiler");
}
