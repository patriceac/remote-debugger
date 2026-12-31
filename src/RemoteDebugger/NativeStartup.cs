using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The installed host keeps the verified DLL and Windows-only service handles.
// Rust selects the operation and parses the arguments before any input is read.
internal sealed record NativeStartup(
    string Route, string? DataRoot, string? Language, string? RestartTarget, int? WaitPid, long? WaitTicks,
    string? Transaction, string? Ticket, bool HasTransaction, bool ResumeUpdate, bool StartInTray,
    bool Silent, bool AdminSetup, bool LoopbackOnly, bool Startup, bool ControllerOnly, bool EnableSupport, bool Security)
{
#if RD_NATIVE_DESKTOP
    private delegate int Plan(byte[] input, nuint length, [Out] byte[] output, nuint capacity);
    private delegate int Cancelled();
    private delegate int Emit(nint text, nuint length);
    private delegate int Dispatch(byte[] input, nuint length, Cancelled cancelled, Emit emit);

    internal static NativeStartup Parse(string[] args)
    {
        var input = JsonSerializer.SerializeToUtf8Bytes(args);
        byte[] output = new byte[checked(input.Length * 2 + 1024)];
        int length = SupportInstaller.UpdateGuard.InvokeStartup<Plan>("rd_startup_plan",
            plan => plan(input, (nuint)input.Length, output, (nuint)output.Length));
        if (length <= 0 || length > output.Length) throw new InvalidDataException("Invalid startup arguments.");
        return JsonSerializer.Deserialize<NativeStartup>(output.AsSpan(0, length), Json.Options)
            ?? throw new InvalidDataException("Missing startup plan.");
    }

    internal sealed record Job(
        string Operation, string? Root, string? Connection, bool Loopback, bool MonitorInput,
        string File, string Path, string Request, string Fingerprint, string Name, string Host, string? SupportId,
        string Mac, string Address, int Port, int Monitor, int Seconds, int Fps, int Delay, string LastFrame, string Report);

    internal static int? Execute(string[] args, CancellationToken ct, out Job? job)
    {
        var input = JsonSerializer.SerializeToUtf8Bytes(new { args, root = Vault.DefaultRoot, installed = NativeStandby.Installed });
        string? output = null;
        int Copy(nint text, nuint length)
        {
            try { output = Marshal.PtrToStringUTF8(text, checked((int)length)); return 1; }
            catch { return 0; }
        }
        int status = SupportInstaller.UpdateGuard.InvokeStartup<Dispatch>("rd_cli_dispatch",
            dispatch => dispatch(input, (nuint)input.Length, () => ct.IsCancellationRequested ? 1 : 0, Copy));
        if (status is < 0 or > 3 || output == null) throw new InvalidDataException("Invalid CLI response.");
        if (status == 3)
        {
            job = JsonSerializer.Deserialize<Job>(output, Json.Options) ?? throw new InvalidDataException("Missing operation.");
            return null;
        }
        job = null;
        Console.Write(output);
        return status;
    }
#else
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
#endif
}
