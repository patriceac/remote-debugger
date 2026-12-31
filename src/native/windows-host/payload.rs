// Resource IDs are private to the signed application. They never come from the
// installer, the network, or a filename supplied at runtime.
pub const PAYLOAD: &[&str] = &[
    "RemoteDebugger.Desktop.trial.json",
    "RemoteDebugger.Desktop.exe",
    "RemoteDebugger.Tray.exe",
    "RemoteDebugger.Standby.exe",
    "RemoteDebugger.Updater.exe",
    "RemoteDebugger.UpdateJob.exe",
    "RemoteDebugger.Notice.dll",
    "RemoteDebugger.FramePrep.dll",
    r"codecs\avcodec-63.dll",
    r"codecs\avutil-61.dll",
    r"codecs\swscale-10.dll",
    r"codecs\swresample-7.dll",
    r"codecs\LICENSE.txt",
];

pub const BASE_ID: usize = 401;
