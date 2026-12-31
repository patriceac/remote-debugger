fn main() {
    let icon = "../assets/RemoteDebugger.ico";
    println!("cargo:rerun-if-changed={icon}");
    winresource::WindowsResource::new()
        .set_icon(icon)
        .set("ProductName", "Remote Debugger")
        .set("FileDescription", "Remote Debugger MCP")
        .set("OriginalFilename", "RemoteDebugger.Mcp.exe")
        .compile()
        .expect("compile MCP resources");
}
