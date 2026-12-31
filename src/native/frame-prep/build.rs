use std::env;

fn main() {
    if env::var_os("CARGO_CFG_WINDOWS").is_some()
        && env::var_os("CARGO_FEATURE_NATIVE_HOST").is_none()
    {
        winresource::WindowsResource::new()
            .set("ProductName", "RemoteDebugger")
            .set("FileDescription", "Remote Debugger")
            .set("OriginalFilename", "RemoteDebugger.FramePrep.dll")
            .set("FileVersion", concat!(env!("CARGO_PKG_VERSION"), ".0"))
            .compile()
            .expect("compile Remote Debugger frame preparation resources");
    }
}
