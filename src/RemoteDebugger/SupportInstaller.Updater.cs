using System.Diagnostics;
using System.Security.Cryptography;
using System.ServiceProcess;
using System.Text.Json;
using Microsoft.Win32;
using RemoteDebugger.Core;
using static RemoteDebugger.SupportPlatformPaths;

namespace RemoteDebugger;

internal static partial class SupportInstaller
{
    // The service enrolls the machine, or assists the registered desktop when receiving is disabled.
    internal static object PrepareUpdater(SupportConfiguration config, string? approved)
    {
        using var held = AcquireUpdateLock(TimeSpan.FromSeconds(5));
        if (UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending))
            throw new InvalidOperationException("Finish the current update first.");
        RequireNoActiveUpdate();
        var directory = WindowsFeed.Install;
        var executable = Path.Combine(directory, WindowsFeed.FileName);
        var command = $"\"{executable}\"";
        foreach (var target in new[] { WindowsFeed.Data, executable, WindowsFeed.Identity, WindowsFeed.Enrolled })
            PrivilegedPathSafety.RequireUnderNonReparseRoot(target, ProductDirectory);
        if (File.Exists(Path.Combine(directory, "removing"))) throw new InvalidOperationException("Uninstall in progress.");
        if (approved != null)
        {
            UpdatePolicy.ValidateSha256(approved, "updater identity");
            if (File.ReadAllText(WindowsFeed.Identity) != approved) throw new InvalidDataException("Updater identity changed.");
            File.WriteAllText(WindowsFeed.Enrolled + ".new", approved);
            UpdateTrial.Replace(WindowsFeed.Enrolled + ".new", WindowsFeed.Enrolled);
            return new { enrolled = true };
        }

        SecureDirectory(directory, config.RegisteredUserSid, allowUserRead: true);
        SecureDirectory(WindowsFeed.Data, config.RegisteredUserSid, allowUserRead: false);
        if (!File.Exists(executable))
        {
            string next = executable + ".new";
            StageUpdater(next, config);
            UpdateTrial.Replace(next, executable);
        }
        VerifyUpdater(executable, config);
        string baseline = Path.Combine(WindowsFeed.Data, "baseline.json");
        if (!File.Exists(baseline) || !File.Exists(WindowsFeed.Receipt))
        {
            AuthenticodeVerifier.VerifyPinnedTrusted(ApplicationExecutable, config.PublisherThumbprint);
            using var app = File.OpenRead(ApplicationExecutable);
            using var service = File.OpenRead(ServiceExecutable);
            var sha256 = Convert.ToHexString(SHA256.HashData(app));
            if (sha256 != Convert.ToHexString(SHA256.HashData(service)))
                throw new InvalidOperationException("Bootstrap requires a matching app and service.");
            UpdateTrial.Write(Path.Combine(WindowsFeed.Data, "platform.json"), config);
            string version = UpdatePolicy.ReleaseVersion(config.ServiceVersion).ToString(3);
            UpdateTrial.Write(baseline, new { version, sha256 });
            new InstalledImages(version, sha256, config.PublisherThumbprint, PollHash.Capture(app), PollHash.Capture(service))
                .Save(InstalledImages.RecordPath);
        }

        const string name = WindowsFeed.ServiceName;
        using var existing = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + name);
        if (existing == null)
        {
            RunSc(true, "create", name, "binPath=", command, "start=", "auto", "obj=", "LocalSystem",
                "DisplayName=", "Remote Debugger Updater");
            RunSc(true, "description", name, "Checks for signed Remote Debugger releases and maintains the app and support service.");
            RunSc(true, "failure", name, "reset=", "86400", "actions=", "restart/10000/restart/60000/restart/180000");
        }
        else if (!string.Equals(existing.GetValue("ImagePath") as string, command, StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("Unexpected updater service registration.");
        using var controller = new ServiceController(name);
        if (controller.Status == ServiceControllerStatus.Stopped) controller.Start();
        controller.WaitForStatus(ServiceControllerStatus.Running, TimeSpan.FromSeconds(15));
        return new { running = true };
    }

    private static Version VerifyUpdater(string path, SupportConfiguration config)
    {
        AuthenticodeVerifier.VerifyPinnedTrusted(path, config.PublisherThumbprint);
        var info = FileVersionInfo.GetVersionInfo(path);
        if (info.OriginalFilename != "RemoteDebugger.Updater.dll") throw new InvalidDataException("Wrong updater product.");
        return UpdatePolicy.ReleaseVersion(info.FileVersion);
    }

    private static Version StageUpdater(string next, SupportConfiguration config)
    {
        PrivilegedPathSafety.RequireUnderNonReparseRoot(next, WindowsFeed.Install);
        using var resource = typeof(SupportInstaller).Assembly.GetManifestResourceStream(WindowsFeed.FileName)
            ?? throw new InvalidOperationException("This build does not carry a signed updater.");
        using (var output = File.Create(next)) { resource.CopyTo(output); output.Flush(true); }
        return VerifyUpdater(next, config);
    }

    private static readonly Version UpdaterMigrationVersion = new(1, 1, 1, 0);

    // Alternate users cannot read the updater's private files. Its protected
    // service registration is visible to them and contains no credentials.
    internal static bool HasMachineUpdater =>
        IsRegisteredUpdater(Path.Combine(WindowsFeed.Install, WindowsFeed.FileName));

    private static bool IsRegisteredUpdater(string exe)
    {
        using var registration = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + WindowsFeed.ServiceName);
        return string.Equals(registration?.GetValue("ImagePath") as string, $"\"{exe}\"", StringComparison.OrdinalIgnoreCase);
    }

#if !RD_NATIVE_DESKTOP
    private static readonly Version CheckNowVersion = new(1, 0, 6, 0);

    internal static object CheckForUpdatesNow()
    {
        if (!UpdaterEnrollment.Ready || !File.Exists(WindowsFeed.Enrolled))
            throw new InvalidOperationException("The Windows updater is not enrolled.");
        if (UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending))
            throw new InvalidOperationException("Finish the current update first.");
        string exe = Path.Combine(WindowsFeed.Install, WindowsFeed.FileName);
        using var updater = new ServiceController(WindowsFeed.ServiceName);
        if (!IsRegisteredUpdater(exe) || updater.Status != ServiceControllerStatus.Running ||
            UpdatePolicy.ReleaseVersion(FileVersionInfo.GetVersionInfo(exe).FileVersion) < CheckNowVersion)
            throw new InvalidOperationException("The Windows updater is not ready for immediate checks.");
        updater.ExecuteCommand(WindowsFeed.CheckNowCommand);
        return new { requested = true };
    }
#endif

    // Explicit, one-time migration. Normal app upgrades leave the independent updater alone.
    internal static void MigrateUpdater(SupportConfiguration config, CancellationToken ct)
    {
        string exe = Path.Combine(WindowsFeed.Install, WindowsFeed.FileName);
        if (!File.Exists(WindowsFeed.Enrolled) || !File.Exists(exe) || ct.IsCancellationRequested) return;
        var old = UpdatePolicy.ReleaseVersion(FileVersionInfo.GetVersionInfo(exe).FileVersion);
        if (old is not { Major: 1, Minor: 0 or 1, Build: >= 0, Revision: 0 } || old >= UpdaterMigrationVersion) return;
        using var background = BackgroundWork.ForThread();
        using var held = AcquireUpdateLock(TimeSpan.FromSeconds(15));
        if (UpdateTrial.IsPending || File.Exists(Path.Combine(WindowsFeed.Install, "removing"))) return;
        RequireNoActiveUpdate();
        string next = exe + ".new", backup = exe + ".previous";
        foreach (var target in new[] { exe, next, backup }) PrivilegedPathSafety.RequireUnderNonReparseRoot(target, ProductDirectory);
        if (!IsRegisteredUpdater(exe)) return;
        using var updater = new ServiceController(WindowsFeed.ServiceName);
        if (updater.Status != ServiceControllerStatus.Running) return;
        try
        {
            if (VerifyUpdater(exe, config) != old || StageUpdater(next, config) != UpdaterMigrationVersion) return;
            ct.ThrowIfCancellationRequested();
            updater.Stop(false);
            updater.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(60));
            bool replaced = false;
            try
            {
                // SCM can report Stopped just before Windows releases the running image.
                for (int attempt = 0; ; attempt++)
                {
                    try { File.Replace(next, exe, backup); break; }
                    catch (Exception ex) when (attempt < 30 && (ex.HResult & 0xffff) is 5 or 32)
                    { Thread.Sleep(100); }
                }
                replaced = true;
                updater.Start();
                updater.WaitForStatus(ServiceControllerStatus.Running, TimeSpan.FromSeconds(30));
            }
            catch
            {
                updater.Refresh();
                if (updater.Status == ServiceControllerStatus.Stopped)
                {
                    if (replaced || (!File.Exists(exe) && VerifyUpdater(backup, config) == old)) UpdateTrial.Replace(backup, exe);
                    updater.Start();
                }
                throw;
            }
            File.Delete(backup);
            // An older updater verified this release but never retained its final file identities.
            // Establish them once during migration, only against its protected commit record.
            string journal = Path.Combine(WindowsFeed.Install, "installed.json");
            if (InstalledImages.Load(InstalledImages.RecordPath) == null && File.Exists(journal))
            {
                var committed = JsonSerializer.Deserialize<JsonElement>(File.ReadAllBytes(journal));
                string hash = committed.Str("sha256"), version = committed.Str("version");
                var app = new PollHash(ApplicationExecutable);
                var service = new PollHash(ServiceExecutable);
                if (version == UpdatePolicy.ReleaseVersion(config.ServiceVersion).ToString(3) &&
                    app.Read() == hash && service.Read() == hash)
                    new InstalledImages(version, hash, config.PublisherThumbprint, app.Previous, service.Previous)
                        .Save(InstalledImages.RecordPath);
            }
            // The installation receipt was sent by the previous service. Confirm the migrated version once.
            updater.ExecuteCommand(WindowsFeed.CheckNowCommand);
        }
        finally { File.Delete(next); }
    }

    private static void RemoveUpdater()
    {
        if (!Directory.Exists(WindowsFeed.Install)) return;
        PrivilegedPathSafety.RequireUnderNonReparseRoot(WindowsFeed.Install, ProductDirectory);
        File.WriteAllText(Path.Combine(WindowsFeed.Install, "removing"), "");
        const string name = WindowsFeed.ServiceName;
        var query = RunSc(false, "query", name);
        if (query.ExitCode == 0)
        {
            using var service = new ServiceController(name);
            if (service.Status != ServiceControllerStatus.Stopped)
            {
                if (service.Status != ServiceControllerStatus.StopPending) service.Stop(false);
                service.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(60));
            }
            RunSc(true, "delete", name);
        }
        else if (query.ExitCode != 1060) throw new InvalidOperationException("Could not verify the updater service.");
        DeleteOwnedDirectory(WindowsFeed.Install, ProductDirectory);
    }
}
