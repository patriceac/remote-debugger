#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// The signed single-file container lends the entry STA and the remaining
// WinForms, deployment and legacy transport objects to the Rust host.
internal sealed class NativeApplication(string[] args) : IDisposable
{
    private delegate int Reply(nint slot, byte[] bytes, nuint length);
    private delegate int Invoke(nint text, nuint length, nint slot, Reply reply);
    private delegate int Cancelled();
    private delegate int Entry(byte[] input, nuint length, Invoke invoke, Cancelled cancelled);

    private readonly CancellationTokenSource ct = new();
    private readonly NativeCliRemote remote = new();
    private NativeStartup.Job? job;
    private NativeStartup plan = null!;
    private bool console;
    private delegate int Accept(nint text, nuint length);
    private delegate int Bootstrap(byte[] input, nuint length, Accept accept);
    private string Root => plan.DataRoot ?? Vault.DefaultRoot;

    internal static int Run(string[] args)
    {
        try
        {
            // Select the source of the signed image only. Rust validates the
            // complete argument list and selects the operation in both cases.
            if (args is [var first, ..] && (first.StartsWith("--installer-", StringComparison.Ordinal) ||
                first.StartsWith("--support-", StringComparison.Ordinal) ||
                first is "--restore-standby" or "--check-standby" or "--recover-update"))
            {
                var input = JsonSerializer.SerializeToUtf8Bytes(args);
                JsonElement action = default;
                int AcceptPlan(nint text, nuint length)
                {
                    try
                    {
                        action = JsonSerializer.Deserialize<JsonElement>(Marshal.PtrToStringUTF8(text, checked((int)length)));
                        return 0;
                    }
                    catch { return 2; }
                }
                int status = SupportInstaller.UpdateGuard.WithInstallModule<Bootstrap, int>(
                    "rd_application_bootstrap", read => read(input, (nuint)input.Length, AcceptPlan));
                // The verified bootstrap image must be unloaded before setup can replace it.
                return status == 0 ? RunInstaller(args, action) : 2;
            }
            using var staged = SupportInstaller.UpdateGuard.StageApplication();
            using var host = new NativeApplication(args);
            return host.Enter();
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); return 2; }
    }

    private int Enter()
    {
        var entry = NativeFrames.Export<Entry>("rd_application_run_v2");
        var input = JsonSerializer.SerializeToUtf8Bytes(new { args, root = Vault.DefaultRoot, installed = NativeStandby.Installed });
        return entry(input, (nuint)input.Length, Call, () => ct.IsCancellationRequested ? 1 : 0);
    }

    private static int RunInstaller(string[] args, JsonElement action) => action.Str("route") switch
    {
        "Restore" => SupportInstaller.UpdateGuard.RestoreStandby(),
        "Preflight" => SupportInstaller.UpdateGuard.Preflight(),
        "Recover" => SupportInstaller.UpdateGuard.Recover(),
        "Upgrade" => SupportInstaller.UpdateGuard.Installer(args[0], action.GetProperty("pid").GetInt32()),
        "CheckUpgrade" => SupportInstaller.CheckUpgradeAsync(args.ElementAtOrDefault(1)).GetAwaiter().GetResult(),
        "RefreshLaunch" => SupportInstaller.LaunchServiceRefresh(args[1], args.ElementAtOrDefault(2)),
        "RefreshWorker" => SupportInstaller.RefreshServiceAfterSignal(args[1], args.ElementAtOrDefault(2)),
        "Provision" => SupportInstaller.ExecuteElevated(args[1]),
        "ProvisionRequest" => SupportInstaller.WriteInstallerProvisionRequest(args[1]),
        "EnsureSupport" => SupportInstaller.EnsureSupportFromInstaller(args[1]),
        "Shutdown" => SupportInstaller.StopForInstaller(),
        "UserCleanup" => SupportInstaller.PrepareOriginalUser(),
        "UserStartup" => SupportInstaller.CreateOriginalUserStartup(),
        "Uninstall" => SupportInstaller.UninstallSupport(),
        "Refresh" => SupportInstaller.RefreshService(),
        "UnattendedAgent" => UnattendedSupport.RunAsync().GetAwaiter().GetResult(),
        _ => 2
    };

    private int Call(nint text, nuint length, nint slot, Reply reply)
    {
        // Never allow an exception to cross a native callback. A failed
        // response must not cause the request to be executed again.
        try
        {
            int status = 0;
            byte[] bytes;
            try
            {
                var request = JsonSerializer.Deserialize<JsonElement>(Marshal.PtrToStringUTF8(text, checked((int)length)));
                bytes = JsonSerializer.SerializeToUtf8Bytes(InvokeWindows(request), Json.Options);
            }
            catch (Exception ex)
            {
                status = ex is OperationCanceledException ? 1 : ex is UnauthorizedAccessException ? 2 : 3;
                if (!console) System.Diagnostics.Trace.WriteLine(ex.GetType().Name);
                bytes = JsonSerializer.SerializeToUtf8Bytes(ex.Message);
            }
            return reply(slot, bytes, (nuint)bytes.Length) == 1 ? status : -1;
        }
        catch { return -1; }
    }

    private object? InvokeWindows(JsonElement request)
    {
        switch (request.Str("action"))
        {
            case "Cli":
                console = true;
                Console.CancelKeyPress += Cancel;
                return null;
            case "Remote":
                job ??= request.GetProperty("job").Deserialize<NativeStartup.Job>(Json.Options)
                    ?? throw new InvalidDataException("Missing CLI operation.");
                return remote.Invoke(job, request.GetProperty("request"), ct);
            case "CliPlatformStatus": return SupportPlatform.GetStatusAsync(ct.Token).GetAwaiter().GetResult();
            case "CliProvision": return SupportPlatform.ProvisionAsync(ct.Token).GetAwaiter().GetResult();
            case "CliCheckNow":
                var local = new Peer(Environment.MachineName, "127.0.0.1", 45832, request.Str("fingerprint"));
                return RemoteClient.ForDiscoveredPeer(local, Vault.DefaultRoot, directOnly: true)
                    .AdminRequestAsync("admin.checkNow", ct.Token, new { updater = request.Str("updater") }).GetAwaiter().GetResult();
            case "CliApprove":
                var device = request.GetProperty("device").Deserialize<ControllerRoster.Row>(Json.Options)
                    ?? throw new InvalidDataException("Missing device.");
                ControllerRoster.ApproveAsync(request.Str("root"), device, ct.Token).GetAwaiter().GetResult();
                return null;
            case "CliPair":
                var peer = request.GetProperty("peer").Deserialize<Peer>(Json.Options)
                    ?? throw new InvalidDataException("Missing pairing target.");
                return RemoteClient.PairFromConsoleAsync(request.Str("root"), peer, request.Str("pin"),
                    request.Str("connection"), ct.Token).GetAwaiter().GetResult();
            case "CliReactivate":
                if (InternetSettings.Load(request.Str("root")) is { } profile)
                    PrivateAccess.Reactivate(request.Str("root"), profile);
                return null;
            case "CliImportNetwork":
                var imported = request.GetProperty("profile").Deserialize<NetworkProfile>(Json.Options)
                    ?? throw new InvalidDataException("Missing network profile.");
                imported.Import(request.Str("root"));
                return null;
            case "SyncPreference": return UnattendedSupport.SyncPreference();
            case "DesktopBinding": return SupportInstaller.UpdateGuard.LaunchBinding(false);
            case "TrayBinding": return SupportInstaller.UpdateGuard.LaunchBinding(true);
            case "TrialReady": return SupportInstaller.UpdateGuard.CanOpenTrial();
            case "UserSoftware": return (int)UserSoftware.RunAsync(args[1]).GetAwaiter().GetResult();
            case "WindowsSharing": return WindowsSharing.Confirm(args[1], args[2], args[3]);
            case "PresenceTray": return ConsoleShare.Run(args[1], presenceTray: true);
            case "ShareDesktop": return ConsoleShare.Run(args[1]);
            case "UnattendedAgent": return UnattendedSupport.RunAsync().GetAwaiter().GetResult();
            case "Initialize":
                plan = request.GetProperty("plan").Deserialize<NativeStartup>(Json.Options)
                    ?? throw new InvalidDataException("Missing startup plan.");
                UiCulture.Initialize(plan.Language ?? LanguagePreference.Load(Root));
                ApplicationConfiguration.Initialize();
                AppTheme.SetPreference(ThemePreference.Load(Root));
                return null;
            case "Restart":
                using (var attended = new MainForm(startAgent: false) { AttendedRestartTarget = plan.RestartTarget })
                    Forms.Application.Run(attended);
                return 0;
            case "SetupAdmin":
                using (var setup = new AdminSetupForm(Root)) return setup.ShowDialog() == Forms.DialogResult.OK;
            case "Relaunch": return SupportPlatform.TryRelaunchManagedAgentAsync(args).GetAwaiter().GetResult();
            case "MachineReceiver": return UnattendedSupport.UsesMachineReceiver(Root);
            case "Registered": return ConsoleShare.RegisteredLaunch(args, Vault.DefaultRoot);
            case "Receiver": return ConsoleShare.RunRegisteredReceiver();
            case "PrepareUpdate":
                SupportPlatform.PrepareUpdateTrialAsync(plan.Transaction!).GetAwaiter().GetResult();
                return null;
            case "ReplacementPending": return SupportPlatform.ReplacementPendingAsync().GetAwaiter().GetResult();
            case "FinalizeProfile": UpdateTrial.FinalizeProfile(Root); return null;
            case "Claim": UnattendedSupport.ClaimDesktopAsync(Root).GetAwaiter().GetResult(); return null;
            case "ShowWindow":
                using (var instance = SingleInstance.TakePrimary())
                    return Program.ShowWindow(plan, instance, request.GetProperty("warning").GetString());
            default: throw new InvalidDataException("Unknown application operation.");
        }
    }

    private void Cancel(object? sender, ConsoleCancelEventArgs e) { e.Cancel = true; ct.Cancel(); }

    public void Dispose()
    {
        if (console) Console.CancelKeyPress -= Cancel;
        remote.Dispose();
        ct.Dispose();
    }
}
#endif
