#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// The verified Rust host runs on the entry STA. These bindings keep WinForms,
// console handles and authenticated service objects on their owning side.
internal sealed class NativeApplication(string[] args) : IDisposable
{
    private delegate int Reply(nint slot, byte[] bytes, nuint length);
    private delegate int Invoke(nint text, nuint length, nint slot, Reply reply);
    private delegate int Cancelled();
    private delegate int Emit(nint text, nuint length);
    private delegate int Entry(byte[] input, nuint length, Invoke invoke, Cancelled cancelled, Emit emit);

    private readonly CancellationTokenSource ct = new();
    private readonly NativeCliRemote remote = new();
    private readonly NativeCliPlatform platform = new();
    private NativeStartup.Job? job;
    private NativeStartup plan = null!;
    private SingleInstance? instance;
    private bool console;
    private JsonElement? bootstrap;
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
                using var setup = new NativeApplication(args);
                int status = SupportInstaller.UpdateGuard.ReadBootstrap<Entry>(entry => setup.Enter(entry, bootstrapOnly: true));
                return status == 0 && setup.bootstrap is { } action ? setup.RunInstaller(action) : 2;
            }
            using var staged = SupportInstaller.UpdateGuard.StageApplication();
            using var host = new NativeApplication(args);
            return host.Enter(NativeFrames.Export<Entry>("rd_application_run"), bootstrapOnly: false);
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); return 2; }
    }

    private int Enter(Entry entry, bool bootstrapOnly)
    {
        var input = JsonSerializer.SerializeToUtf8Bytes(new { args, root = Vault.DefaultRoot, installed = NativeStandby.Installed });
        return entry(input, (nuint)input.Length, bootstrapOnly ? Defer : Call, () => ct.IsCancellationRequested ? 1 : 0, Write);
    }

    private int Defer(nint text, nuint length, nint slot, Reply reply)
    {
        try
        {
            if (bootstrap != null) return -1;
            bootstrap = JsonSerializer.Deserialize<JsonElement>(Marshal.PtrToStringUTF8(text, checked((int)length)));
            return reply(slot, [(byte)'0'], 1) == 1 ? 0 : -1;
        }
        catch { return -1; }
    }

    private int RunInstaller(JsonElement action) => action.Str("action") switch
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

    private static int Write(nint text, nuint length)
    {
        try { Console.Write(Marshal.PtrToStringUTF8(text, checked((int)length))); return 1; }
        catch { return 0; }
    }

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
                Native.AttachConsole(uint.MaxValue);
                console = true;
                Console.CancelKeyPress += Cancel;
                return null;
            case "Remote":
            case "Platform":
                job ??= request.GetProperty("job").Deserialize<NativeStartup.Job>(Json.Options)
                    ?? throw new InvalidDataException("Missing CLI operation.");
                var call = request.GetProperty("request");
                return request.Str("action") == "Remote" ? remote.Invoke(job, call, ct) : platform.Invoke(job, call, ct);
            case "SyncPreference": return UnattendedSupport.SyncPreference();
            case "Workspace": return SupportInstaller.UpdateGuard.TryOpenTrialDesktop(request.GetProperty("controllerOnly").GetBoolean());
            case "Tray": return NativeStandby.StartTray();
            case "UserSoftware": return (int)UserSoftware.RunAsync(args[1]).GetAwaiter().GetResult();
            case "WindowsSharing": return WindowsSharing.Confirm(args[1], args[2], args[3]);
            case "PresenceTray": return ConsoleShare.Run(args[1], presenceTray: true);
            case "ShareDesktop": return ConsoleShare.Run(args[1]);
            case "UnattendedAgent": return UnattendedSupport.RunAsync().GetAwaiter().GetResult();
            case "ElevatedJob": return ElevatedJob.ExecuteAsync(args[1]).GetAwaiter().GetResult();
            case "UiJob":
                Forms.Application.SetHighDpiMode(Forms.HighDpiMode.PerMonitorV2);
                return UiAutomationJob.Execute(args[1]);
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
            case "PendingAdmin": return File.Exists(new UpdateAdminStore(Root).PendingPath);
            case "IsAdmin": return new UpdateAdminStore(Root).IsAdmin;
            case "SetupAdmin":
                using (var setup = new AdminSetupForm(Root)) return setup.ShowDialog() == Forms.DialogResult.OK;
            case "Relaunch": return SupportPlatform.TryRelaunchManagedAgentAsync(args).GetAwaiter().GetResult();
            case "MachineReceiver": return UnattendedSupport.UsesMachineReceiver(Root);
            case "Acquire":
                instance ??= SingleInstance.ForCurrentSession(plan.LoopbackOnly, plan.DataRoot);
                return instance.TryAcquire();
            case "Registered": return ConsoleShare.RegisteredLaunch(args, Vault.DefaultRoot);
            case "Receiver": return ConsoleShare.RunRegisteredReceiver();
            case "Activate": return instance!.ActivateExistingAsync().GetAwaiter().GetResult();
            case "PrepareUpdate":
                SupportPlatform.PrepareUpdateTrialAsync(plan.Transaction!).GetAwaiter().GetResult();
                return null;
            case "ApplicationPath":
                return string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase);
            case "ReplacementPending": return SupportPlatform.ReplacementPendingAsync().GetAwaiter().GetResult();
            case "FinalizeProfile": UpdateTrial.FinalizeProfile(Root); return null;
            case "Claim": UnattendedSupport.ClaimDesktopAsync(Root).GetAwaiter().GetResult(); return null;
            case "ShowWindow": return Program.ShowWindow(plan, instance!, request.GetProperty("warning").GetString());
            default: throw new InvalidDataException("Unknown application operation.");
        }
    }

    private void Cancel(object? sender, ConsoleCancelEventArgs e) { e.Cancel = true; ct.Cancel(); }

    public void Dispose()
    {
        if (console) Console.CancelKeyPress -= Cancel;
        instance?.Dispose();
        remote.Dispose();
        ct.Dispose();
    }
}
#endif
