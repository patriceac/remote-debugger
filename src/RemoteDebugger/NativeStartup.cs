namespace RemoteDebugger;

// The installed host keeps the verified DLL and Windows-only service handles.
// Rust selects the operation and parses the arguments before any input is read.
#if RD_NATIVE_DESKTOP
internal sealed record NativeStartup(
    string? DataRoot, string? Language, string? RestartTarget, string? Transaction, string? Ticket,
    bool StartInTray, bool LoopbackOnly, bool ControllerOnly, bool EnableSupport, bool Security)
{
    internal sealed record Job(
        string? Root, string? Connection, bool Loopback, string File, string Path,
        int Monitor, int Seconds, int Fps);
}
#else
internal sealed record NativeStartup(
    string Route, string? DataRoot, string? Language, string? RestartTarget, int? WaitPid, long? WaitTicks,
    string? Transaction, string? Ticket, bool HasTransaction, bool ResumeUpdate, bool StartInTray,
    bool Silent, bool AdminSetup, bool LoopbackOnly, bool Startup, bool ControllerOnly, bool EnableSupport, bool Security)
{
    // The standard Windows build ships without the Rust desktop payload.
    internal static NativeStartup Parse(string[] args)
    {
        int wait = Array.IndexOf(args, "--wait-for-process-exit");
        int transaction = Array.IndexOf(args, "--update-transaction");
        bool tray = WindowLifetime.StartInTray(args);
        string? Value(string flag) => Array.IndexOf(args, flag) is int i && i >= 0 ? args.ElementAtOrDefault(i + 1) : null;
        string route = args switch
        {
            ["--sync-support-preference"] => "Reject",
            ["--user-software", _] => "UserSoftware",
            ["--windows-sharing", _, _, _] => "WindowsSharing",
            ["--presence-tray", _] => "PresenceTray",
            ["--share-desktop", _] => "ShareDesktop",
            _ when args.Contains("--unattended-agent") => "UnattendedAgent",
            ["--elevated-job", _] => "ElevatedJob",
            ["--ui-job", _] => "UiJob",
            ["cli", ..] => "Cli",
            ["--startup"] => "Startup",
            _ => "RunClient"
        };
        return new(route, Value("--data-root"), Value("--ui-language"),
            args is ["--restart-connected", var target] && !string.IsNullOrWhiteSpace(target) ? target : null,
            wait >= 0 && int.TryParse(args.ElementAtOrDefault(wait + 1), out var pid) ? pid : null,
            wait >= 0 && long.TryParse(args.ElementAtOrDefault(wait + 2), out var ticks) ? ticks : null,
            Value("--update-transaction"), Value("--resume-update"), transaction >= 0, args.Contains("--resume-update"),
            tray, tray || args.Contains("--resume-restart"), args.Contains("--admin-setup"), args.Contains("--loopback-only"),
            args.Contains("--startup"), args.Contains("--controller"),
            args.Contains("--enable-support") || args.Contains("--resume-update") || args.Contains("--resume-restart"), args.Contains("--security"));
    }
}
#endif
