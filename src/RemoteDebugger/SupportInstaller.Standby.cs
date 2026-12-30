using System.Diagnostics;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.ServiceProcess;
using System.Text.Json;
using Microsoft.Win32;
using RemoteDebugger.Core;
using static RemoteDebugger.SupportPlatformPaths;

namespace RemoteDebugger;

internal static partial class SupportInstaller
{
    internal static partial class UpdateGuard
    {
        private static string Updater => Path.Combine(WindowsFeed.Install, WindowsFeed.FileName);
        private static string UpdateJob => Path.Combine(WindowsFeed.Install, "RemoteDebugger.UpdateJob.exe");
        private static string StandbyStatus => Path.Combine(StateDirectory, "standby.json");
        private static string CommonStartup => PrivilegedPathSafety.RequireUnderNonReparseRoot(
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.CommonStartup), "Remote Debugger.lnk"),
            Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData));
        private static string[] Sidecars => [NativeStandby.ServicePath, NativeStandby.TrayPath, UpdateJob];

        // This experiment is a local upgrade from the verified release. It cannot
        // be used for enrollment, an unattended remote upgrade or a fresh install.
#if RD_TRIAL_BOOTSTRAP
        private const string TrialMachine = "PC-YOLANDE2";
#else
        private const string TrialMachine = "PC-PATRICE";
#endif
        internal static bool TrialHost(string machine, Version version, bool remote, bool busy) =>
            !remote && !busy && machine.Equals(TrialMachine, StringComparison.OrdinalIgnoreCase) &&
            version == new Version(0, 12, 6, 0);

        // A second local build must keep the original stable rollback slot.
        // Use the installed trial's own signed recovery path before arming a fresh upgrade.
        private static GuardedRelease PreviousTrial(SupportConfiguration config)
        {
            var old = Read<GuardedRelease>(LastGood);
            if (!Environment.MachineName.Equals("PC-PATRICE", StringComparison.OrdinalIgnoreCase) || !NativeStandby.Trial ||
                UpdatePolicy.ReleaseVersion(config.ServiceVersion) != new Version(0, 12, 7, 0) ||
                old.Abort || old.TransactionId != null || old.PreviousUpdater == null || old.Application != old.Service ||
                old.Publisher != config.PublisherThumbprint || NativeStandby.Busy || UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending))
                throw new InvalidOperationException("The installed trial cannot be replaced right now.");
            Verify(ApplicationExecutable, old.Candidate, old.Publisher);
            Verify(ServiceExecutable, old.Candidate, old.Publisher);
            AuthenticodeVerifier.VerifyPinnedTrusted(Environment.ProcessPath!, old.Publisher);
            RequireDesktopIdle(old);
            if (HasDesktopPayload)
            {
                if (old.Desktop is not { } slot) RequireEmptyDesktopSlot();
                else
                {
                    if (Digest(DesktopPath("build-info.json")) != slot.Metadata)
                        throw new InvalidDataException("The installed trial metadata changed.");
                    VerifyCodecInventory(DesktopPath("codecs"), DesktopPins(old.Publisher));
                }
            }
            return old;
        }

        private static void RestoreBeforeTrialRefresh()
        {
            var prior = PreviousTrial(Read<SupportConfiguration>(ConfigurationPath));
            using var restore = Process.Start(new ProcessStartInfo(ApplicationExecutable, "--restore-standby")
                { UseShellExecute = false, WorkingDirectory = ProductDirectory }) ?? throw new IOException("Recovery did not start.");
            if (!restore.WaitForExit(60000)) throw new IOException("The installed trial did not finish recovery.");
            if (restore.ExitCode == 9) throw new DesktopBusyException();
            if (restore.ExitCode != 0) throw new IOException("The installed trial declined recovery.");
            using var deadline = new CancellationTokenSource(TimeSpan.FromMinutes(3));
            while (UpdateTrial.IsPending)
            {
                deadline.Token.ThrowIfCancellationRequested();
                Thread.Sleep(250);
            }
            Verify(ApplicationExecutable, prior.Application, prior.Publisher);
            Verify(ServiceExecutable, prior.Service, prior.Publisher);
            Verify(Updater, prior.PreviousUpdater!, prior.Publisher);
        }

        // Run from the signed staging directory as the desktop user, before UAC.
        // Inspect the exact embedded bytes using the installer's own trust checks.
        internal static int Preflight()
        {
            if (!NativeStandby.Trial || NativeStandby.Installed || Native.IsElevated()) return 3;
            try
            {
                var config = Read<SupportConfiguration>(ConfigurationPath);
                bool repeat = SupportServiceRegistration.HasStandby;
                if (!SupportServiceRegistration.SupportsStandby(FileVersionInfo.GetVersionInfo(Environment.ProcessPath!).Comments)) return 8;
#if RD_NATIVE_DESKTOP
                using var native = new NativeInstall(preflight: true);
#endif
                if (repeat) PreviousTrial(config);
                else if (!TrialHost(Environment.MachineName, UpdatePolicy.ReleaseVersion(config.ServiceVersion),
                    false, NativeStandby.Busy) || UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending) ||
                    !IsRegisteredUpdater(Updater) || File.Exists(CommonStartup)) return 4;
                string publisher = config.PublisherThumbprint;
                AuthenticodeVerifier.VerifyPinnedTrusted(Environment.ProcessPath!, publisher);
                if (HasDesktopPayload) PreflightDesktopSlot(publisher);
                Verify(ServiceExecutable, Digest(ApplicationExecutable), publisher);
                if (VerifyUpdater(Updater, config) != (repeat ? new Version(1, 2, 0, 0) : new Version(1, 1, 1, 0))) return 5;
                foreach (string target in Sidecars.Append(Updater))
                {
                    string name = Path.GetFileName(target);
                    using var embedded = typeof(SupportInstaller).Assembly.GetManifestResourceStream(name);
                    if (embedded == null) return 6;
                    string path = Path.GetFullPath(Path.Combine(AppContext.BaseDirectory, "..", "payload", name));
                    Verify(path, Convert.ToHexString(SHA256.HashData(embedded)), publisher);
                    if (FileVersionInfo.GetVersionInfo(path).OriginalFilename !=
                        (target == UpdateJob || target == Updater ? "RemoteDebugger.Updater.dll" : name)) return 7;
                }
                return 0;
            }
            catch (DesktopBusyException ex) { Trace.WriteLine(ex.Message); return 9; }
            catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); return 2; }
        }

        private static string SnapshotStandby(string id, SupportConfiguration config, bool remote, string app, string service)
        {
            if (!TrialHost(Environment.MachineName, UpdatePolicy.ReleaseVersion(config.ServiceVersion), remote, NativeStandby.Busy) ||
                app != service || !File.Exists(WindowsFeed.Receipt) || !File.Exists(WindowsFeed.Enrolled) ||
                !IsRegisteredUpdater(Updater) || VerifyUpdater(Updater, config) != new Version(1, 1, 1, 0))
                throw new InvalidOperationException($"The local trial requires an idle, enrolled {TrialMachine} running 0.12.6.");
            using var prior = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + NativeStandby.ServiceName);
            if (prior != null || Sidecars.Any(File.Exists) || File.Exists(CommonStartup))
                throw new InvalidOperationException("The local trial is already installed. Restore the previous release first.");
            foreach (var target in Sidecars.Append(Updater))
                PrivilegedPathSafety.RequireUnderNonReparseRoot(target, ProductDirectory);
            using var updater = new ServiceController(WindowsFeed.ServiceName);
            if (updater.Status != ServiceControllerStatus.Running)
                throw new InvalidOperationException("The updater must be running before this upgrade.");
            string old = Digest(Updater);
            CopyDurable(Updater, Backup(id, "updater"));
            Verify(Backup(id, "updater"), old, config.PublisherThumbprint);
            return old;
        }

        private static void Extract(string target, string publisher)
        {
            var name = Path.GetFileName(target);
            string next = PrivilegedPathSafety.RequireUnderNonReparseRoot(target + ".new", ProductDirectory);
            using var source = typeof(SupportInstaller).Assembly.GetManifestResourceStream(name)
                ?? throw new InvalidDataException("Missing local trial resource " + name);
            using (var output = new FileStream(next, FileMode.Create, FileAccess.Write, FileShare.None))
            { source.CopyTo(output); output.Flush(true); }
            AuthenticodeVerifier.VerifyPinnedTrusted(next, publisher);
            string expected = target == UpdateJob ? "RemoteDebugger.Updater.dll" : name;
            if (FileVersionInfo.GetVersionInfo(next).OriginalFilename != expected)
                throw new InvalidDataException("Unexpected local trial resource " + name);
            UpdateTrial.Replace(next, target);
        }

        private static void InstallStandby(GuardedRelease record)
        {
            if (!NativeStandby.Trial || NativeStandby.Busy || record.TransactionId != null ||
                !IsRegisteredUpdater(Updater) || Digest(Updater) != record.PreviousUpdater)
                throw new InvalidOperationException("Local trial preconditions changed.");
            var config = Read<SupportConfiguration>(ConfigurationPath);
            foreach (string target in Sidecars) Extract(target, record.Publisher);
            var tray = new FileInfo(NativeStandby.TrayPath);
            var acl = tray.GetAccessControl(AccessControlSections.Access);
            if (ConsoleShareBroker.AllowInteractiveLaunch(acl)) tray.SetAccessControl(acl);
            var next = Updater + ".new";
            if (StageUpdater(next, config) != new Version(1, 2, 0, 0))
                throw new InvalidDataException("Unexpected updater version.");
            SwapUpdater(next);
            const string name = NativeStandby.ServiceName;
            RunSc(true, "create", name, "type=", "own", "binPath=", $"\"{NativeStandby.ServicePath}\"",
                "start=", "auto", "obj=", "LocalSystem", "DisplayName=", "Remote Debugger background receiver");
            RunSc(true, "description", name, "Maintains Remote Debugger availability and starts the session broker on demand.");
            RunSc(true, "failure", name, "reset=", "86400", "actions=", "restart/5000/restart/15000/restart/60000");
            RunSc(true, "config", ServiceName, "start=", "demand");
            DeleteIfExists(StandbyStatus);
            using var receiver = new ServiceController(name);
            receiver.Start();
            receiver.WaitForStatus(ServiceControllerStatus.Running, TimeSpan.FromSeconds(20));
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(90));
            FirewallManager.EnsureAsync(NativeStandby.ServicePath, timeout.Token).GetAwaiter().GetResult();
            WaitForStandby(timeout.Token);
            // Same shortcut name as the existing user's entry so Windows still
            // honors a disabled startup item. The tray enforces one icon per login.
            WriteStartupLink(CommonStartup, NativeStandby.TrayPath);
        }

        private static void WaitForStandby(CancellationToken ct)
        {
            while (true)
            {
                ct.ThrowIfCancellationRequested();
                if (File.Exists(StandbyStatus))
                {
                    var status = Read<JsonElement>(StandbyStatus);
                    ServiceProcessIdentity.VerifyStandby(status.Int("pid"));
                    if (status.Str("version") != "0.12.7") throw new InvalidDataException("Unexpected receiver version.");
                    switch (status.Str("state"))
                    {
                        case "ready": case "disabled": case "revoked": return;
                        case "invalid": case "unsupported":
                            throw new InvalidDataException("The installed support profile could not be loaded.");
                    }
                }
                Thread.Sleep(150);
            }
        }

        private static void StopService(ServiceController controller)
        {
            if (controller.Status == ServiceControllerStatus.Stopped) return;
            if (controller.Status != ServiceControllerStatus.StopPending) controller.Stop(false);
            controller.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(60));
        }

        private static void SwapUpdater(string next)
        {
            if (!IsRegisteredUpdater(Updater)) throw new InvalidOperationException("Unexpected updater service.");
            using var updater = new ServiceController(WindowsFeed.ServiceName);
            StopService(updater);
            for (int attempt = 0; ; attempt++)
            {
                try { UpdateTrial.Replace(next, Updater); break; }
                catch (IOException ex) when (attempt < 50 && ex.InnerException is System.ComponentModel.Win32Exception { NativeErrorCode: 5 or 32 })
                { Thread.Sleep(100); }
            }
            updater.Start();
            updater.WaitForStatus(ServiceControllerStatus.Running, TimeSpan.FromSeconds(30));
        }

        // Reversible even following loss of power during extraction or registration.
        internal static void RemoveStandby(GuardedRelease? record)
        {
            DeleteIfExists(CommonStartup);
            using (var registration = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + NativeStandby.ServiceName))
            {
                if (registration != null)
                {
                    if (!string.Equals(registration.GetValue("ImagePath") as string, $"\"{NativeStandby.ServicePath}\"", StringComparison.OrdinalIgnoreCase) ||
                        !string.Equals(registration.GetValue("ObjectName") as string, "LocalSystem", StringComparison.OrdinalIgnoreCase))
                        throw new InvalidOperationException("Unexpected receiver service.");
                    using var service = new ServiceController(NativeStandby.ServiceName);
                    StopService(service);
                    RunSc(true, "delete", NativeStandby.ServiceName);
                }
            }
            if (record?.PreviousUpdater is { } old)
            {
                string next = PrivilegedPathSafety.RequireUnderNonReparseRoot(Updater + ".new", ProductDirectory);
                CopyDurable(Backup(record.Id, "updater"), next);
                Verify(next, old, record.Publisher);
                SwapUpdater(next);
                using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(90));
                FirewallManager.EnsureAsync(ApplicationExecutable, timeout.Token).GetAwaiter().GetResult();
            }
            foreach (var process in Process.GetProcessesByName("RemoteDebugger.Tray"))
            using (process)
            {
                try
                {
                    if (process.MainModule?.FileName is { } exe && PathsEqual(exe, NativeStandby.TrayPath))
                    { process.Kill(); process.WaitForExit(5000); }
                }
                catch (InvalidOperationException) when (process.HasExited) { }
            }
            foreach (var target in Sidecars)
            {
                DeleteIfExists(PrivilegedPathSafety.RequireUnderNonReparseRoot(target, ProductDirectory));
                DeleteIfExists(PrivilegedPathSafety.RequireUnderNonReparseRoot(target + ".new", ProductDirectory));
            }
            DeleteIfExists(StandbyStatus);
        }

        internal static int RestoreStandby()
        {
            if (!Native.IsElevated() || !PathsEqual(Environment.ProcessPath!, ApplicationExecutable)) return 3;
            try
            {
                using var held = AcquireUpdateLock(TimeSpan.FromSeconds(30));
                RequireNoActiveUpdate();
                if (Current != null || NativeStandby.Busy) return 4;
                var record = Read<GuardedRelease>(LastGood);
                if (record.TransactionId != null || record.PreviousUpdater == null) return 3;
                foreach (string path in new[] { ApplicationExecutable, ServiceExecutable, Worker })
                    Verify(path, record.Candidate, record.Publisher);
                Verify(Backup(record.Id, "app"), record.Application, record.Publisher);
                Verify(Backup(record.Id, "service"), record.Service, record.Publisher);
                Verify(Backup(record.Id, "updater"), record.PreviousUpdater, record.Publisher);
#if RD_NATIVE_DESKTOP
                using var native = new NativeInstall();
                if (record.Desktop is { } slot) VerifySavedState(record.Id, slot);
#endif
                RequireDesktopIdle(record);
                RegisterRecovery();
                Abort(record);
                return 0;
            }
            catch (DesktopBusyException ex) { TryWriteMaintenanceError("restore-standby-error.txt", ex); return 9; }
            catch (Exception ex) { TryWriteMaintenanceError("restore-standby-error.txt", ex); return 2; }
        }
    }
}
