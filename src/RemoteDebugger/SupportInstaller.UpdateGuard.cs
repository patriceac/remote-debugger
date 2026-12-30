using System.Diagnostics;
using System.Security.Cryptography;
using System.ServiceProcess;
using System.Text.Json;
using RemoteDebugger.Core;
using static RemoteDebugger.SupportPlatformPaths;

namespace RemoteDebugger;

// There is a single pending decision per machine. Files under TransactionsDirectory
// are SYSTEM/admin-only. The desktop can read the marker but cannot change it.
internal sealed record GuardedRelease(string Id, string? TransactionId, int Owner, long OwnerStart,
    DateTimeOffset Deadline, string Candidate, string Application, string Service, string Publisher,
    bool Relaunch, bool Abort = false, string? PreviousUpdater = null,
    [property: System.Text.Json.Serialization.JsonIgnore(Condition = System.Text.Json.Serialization.JsonIgnoreCondition.WhenWritingNull)]
    NativeDesktopSlot? Desktop = null)
{
#if !RD_NATIVE_DESKTOP
    internal bool RollBack(bool ownerAlive, DateTimeOffset now) =>
        Abort || !ownerAlive || now >= Deadline;
#endif
}

internal static partial class SupportInstaller
{
    internal static partial class UpdateGuard
    {
        private const string TaskName = "RemoteDebugger-UpdateRecovery";
        private static string Worker => Path.Combine(InstallDirectory, "RemoteDebugger.Recovery.exe");
        private static string LastGood => Path.Combine(InstallDirectory, "previous-update.json");
        private static string BuildInfo => Path.Combine(ProductDirectory, "build-info.json");
        private static string Backup(string id, string name) => Guid.TryParseExact(id, "N", out _)
            ? PrivilegedPathSafety.RequireUnderNonReparseRoot(Path.Combine(TransactionsDirectory, id + ".old-" + name), StateDirectory)
            : throw new InvalidDataException("Invalid rollback identifier.");
        private static T Read<T>(string path) => JsonSerializer.Deserialize<T>(File.ReadAllBytes(path), Json.Options)
            ?? throw new InvalidDataException("Missing upgrade record.");
        private static GuardedRelease? Current => File.Exists(UpdateTrial.Marker) ? Read<GuardedRelease>(UpdateTrial.Marker) : null;

        internal static bool Owns(string transactionId) => Current?.TransactionId == transactionId;

        private static string Digest(string path)
        {
            using var stream = File.OpenRead(path);
            return Convert.ToHexString(SHA256.HashData(stream));
        }

        internal static void CopyDurable(string source, string destination)
        {
            using var input = File.OpenRead(source);
            using var output = new FileStream(destination, FileMode.Create, FileAccess.Write, FileShare.None);
#if RD_NATIVE_DESKTOP
            NativeInstall.Copy(input, output);
#else
            input.CopyTo(output);
            output.Flush(true);
#endif
        }

        private static string? Verify(string path, string digest, string publisher)
        {
            using var held = File.OpenRead(path);
            if (!UpdatePolicy.FixedHexEquals(Convert.ToHexString(SHA256.HashData(held)), digest))
                throw new InvalidDataException("The update file changed.");
            AuthenticodeVerifier.VerifyPinnedTrusted(path, publisher);
            return PollHash.Capture(held);
        }

        // Register before publishing the marker or stopping the old service. An
        // interrupted task setup leaves the installation untouched.
        private static void RegisterRecovery()
        {
            dynamic scheduler = Activator.CreateInstance(Type.GetTypeFromProgID("Schedule.Service", true)!)!;
            scheduler.Connect();
            dynamic task = scheduler.NewTask(0);
            task.RegistrationInfo.Description = "Restore the previous Remote Debugger release if an update is interrupted.";
            task.Settings.DisallowStartIfOnBatteries = false;
            task.Settings.StopIfGoingOnBatteries = false;
            task.Settings.StartWhenAvailable = true;
            task.Settings.ExecutionTimeLimit = "PT5M";
            task.Triggers.Create(8); // Boot
            dynamic timer = task.Triggers.Create(1);
            timer.StartBoundary = DateTime.Now.AddSeconds(10).ToString("yyyy-MM-dd'T'HH:mm:ss", System.Globalization.CultureInfo.InvariantCulture);
            timer.Repetition.Interval = "PT1M";
            dynamic action = task.Actions.Create(0);
            action.Path = Worker;
            action.Arguments = "--recover-update";
            action.WorkingDirectory = InstallDirectory;
            scheduler.GetFolder(@"\").RegisterTaskDefinition(TaskName, task, 6, "SYSTEM", null, 5);
        }

        private static void RecoveryTask(bool run)
        {
            try
            {
                dynamic scheduler = Activator.CreateInstance(Type.GetTypeFromProgID("Schedule.Service", true)!)!;
                scheduler.Connect();
                dynamic root = scheduler.GetFolder(@"\");
                if (run) root.GetTask(TaskName).Run(null);
                else root.DeleteTask(TaskName, 0);
            }
            catch (Exception ex) { Trace.WriteLine("Recovery task cleanup: " + ex.GetType().Name); }
        }

        private static void Arm(int ownerId, PrivilegedUpdateTransaction? remote, byte[]? nativeBuild = null)
        {
            if (Current != null) throw new InvalidOperationException("Another upgrade is in progress.");
            if (remote == null) RequireNoActiveUpdate();
            var config = Read<SupportConfiguration>(ConfigurationPath);
            if (!PathsEqual(config.RegisteredApplicationPath, ApplicationExecutable) || config.ProtocolVersion != ProtocolVersion)
                throw new InvalidOperationException("Repair the registered installation first.");
            string publisher = config.PublisherThumbprint;
#if RD_TRIAL_BOOTSTRAP
            // Only the unchanged, signed controller image goes into the recovery and application slots.
            string source = TrialBootstrap.Candidate();
#else
            string source = Environment.ProcessPath!;
#endif
            using var candidateLock = File.OpenRead(source);
            AuthenticodeVerifier.VerifyPinnedTrusted(source, publisher);
            string candidate = Digest(source);
#if RD_TRIAL_BOOTSTRAP
            TrialBootstrap.VerifyPayload(candidate);
#endif
            var app = ApplicationExecutable;
            var owner = ProcessIdentity.Capture(ownerId);
            if (remote != null)
            {
                if (!PathsEqual(source, ApplicationExecutable) || remote.NewProcessId != ownerId ||
                    remote.State != UpdateTransactionState.AwaitingStartupHealth ||
                    !PathsEqual(owner.ExecutablePath, ApplicationExecutable) || owner.UserSid != remote.UserSid ||
                    owner.SessionId != remote.SessionId || !UpdatePolicy.FixedHexEquals(remote.Candidate.Sha256, candidate) ||
                    remote.ReconnectExpiresUtc <= DateTimeOffset.UtcNow)
                    throw new UnauthorizedAccessException("Unexpected update owner or candidate.");
                app = PrivilegedPathSafety.RequireUnderNonReparseRoot(remote.ProtectedBackupPath, TransactionsDirectory);
            }
            foreach (string file in new[] { ApplicationExecutable, ServiceExecutable, Worker, UpdateTrial.Marker, LastGood })
                PrivilegedPathSafety.RequireUnderNonReparseRoot(file, Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
            Directory.CreateDirectory(TransactionsDirectory);
            string id = Guid.NewGuid().ToString("N");
            string previous = remote?.Previous.Sha256 ?? Digest(app), service = Digest(ServiceExecutable);
            if (nativeBuild != null) RequireEmptyDesktopSlot();
            string? updater = NativeStandby.Trial ? SnapshotStandby(id, config, remote != null, previous, service) : null;
            CopyDurable(app, Backup(id, "app"));
            CopyDurable(ServiceExecutable, Backup(id, "service"));
            Verify(Backup(id, "app"), previous, publisher);
            Verify(Backup(id, "service"), service, publisher);
            string SaveState(string path, string name)
            {
                using var held = File.OpenRead(path);
                string hash = Convert.ToHexString(SHA256.HashData(held));
                string backup = Backup(id, name);
                CopyDurable(path, backup);
                if (Digest(backup) != hash) throw new InvalidDataException($"Incomplete {name} backup.");
                return hash;
            }
            string configuration = SaveState(ConfigurationPath, "config");
            string? receipt = MachineMarkerAbsent(ProvisioningReceiptPath) ? null : SaveState(ProvisioningReceiptPath, "receipt");
            string? metadata = MachineMarkerAbsent(BuildInfo) ? null : SaveState(BuildInfo, "build");
            CopyDurable(source, Worker + ".new");
            Verify(Worker + ".new", candidate, publisher);
            UpdateTrial.Replace(Worker + ".new", Worker);
            RegisterRecovery();
            var desktop = nativeBuild == null ? null : new NativeDesktopSlot(
                ResourceDigest(DesktopName), Convert.ToHexString(SHA256.HashData(nativeBuild)),
                metadata, configuration, receipt);
            var record = new GuardedRelease(id, remote?.TransactionId, ownerId, owner.StartTicks,
                remote?.ReconnectExpiresUtc ?? DateTimeOffset.UtcNow.AddMinutes(15), candidate, previous, service, publisher,
                remote != null || IsApplicationRunning(), PreviousUpdater: updater, Desktop: desktop);
            UpdateTrial.Write(UpdateTrial.Marker, record);
        }

        private static bool IsApplicationRunning()
        {
            foreach (var process in Process.GetProcessesByName("RemoteDebugger"))
            using (process)
            {
                try { if (process.Id != Environment.ProcessId && process.MainModule?.FileName is { } path && PathsEqual(path, ApplicationExecutable)) return true; }
                catch (Exception ex) when (ex is InvalidOperationException or System.ComponentModel.Win32Exception) { }
            }
            return false;
        }

        private static long OwnerStart(GuardedRelease record)
        {
            try
            {
                using var owner = Process.GetProcessById(record.Owner);
                return owner.HasExited ? 0 : owner.StartTime.ToUniversalTime().Ticks;
            }
            catch (Exception ex) when (ex is ArgumentException or InvalidOperationException) { return 0; }
        }

        private enum Decision { Wait, Restore, Finish }
        private static Decision Decide(GuardedRelease record, bool completed = false)
        {
#if RD_NATIVE_DESKTOP
            return NativeInstall.Export<NativeInstall.Resolve>("rd_install_decide")(
                completed ? 1 : 0, record.Abort ? 1 : 0, record.OwnerStart, completed ? 0 : OwnerStart(record),
                record.Deadline.UtcTicks, DateTimeOffset.UtcNow.UtcTicks) switch
            {
                0 => Decision.Wait, 1 => Decision.Restore, 2 => Decision.Finish,
                _ => throw new InvalidDataException("Invalid upgrade decision.")
            };
#else
            if (completed) return Decision.Finish;
            return record.RollBack(record.OwnerStart > 0 && OwnerStart(record) == record.OwnerStart,
                DateTimeOffset.UtcNow) ? Decision.Restore : Decision.Wait;
#endif
        }

        internal static void ArmRemote(string transactionId)
        {
            using var held = AcquireUpdateLock(TimeSpan.FromSeconds(15));
            var transaction = PrivilegedUpdateManager.ReadTransaction(transactionId);
            Arm(transaction.NewProcessId ?? throw new InvalidOperationException("Candidate has not started."), transaction);
        }

        internal static InstalledImages CheckCandidate(string? transactionId)
        {
            var record = Current ?? throw new InvalidOperationException("Missing recovery snapshot.");
            if (record.TransactionId != transactionId || Decide(record) != Decision.Wait)
                throw new InvalidOperationException("Update is expired or cancelled.");
            var app = Verify(ApplicationExecutable, record.Candidate, record.Publisher);
            var service = Verify(ServiceExecutable, record.Candidate, record.Publisher);
            var config = Read<SupportConfiguration>(ConfigurationPath);
            if (config.PublisherThumbprint != record.Publisher ||
                UpdatePolicy.ReleaseVersion(config.ServiceVersion) != UpdatePolicy.ReleaseVersion(FileVersionInfo.GetVersionInfo(ApplicationExecutable).FileVersion))
                throw new InvalidOperationException("Service configuration does not match the candidate.");
            if (transactionId != null) ServiceProcessIdentity.VerifyRunningService(Environment.ProcessId);
            else WaitForServiceReady();
            return new(UpdatePolicy.ReleaseVersion(config.ServiceVersion).ToString(3), record.Candidate, record.Publisher, app, service);
        }

        internal static int Installer(string operation, int pid)
        {
            if (!Native.IsElevated() || pid <= 0) return 3;
            try
            {
#if RD_NATIVE_DESKTOP
                using var native = new NativeInstall();
#endif
                byte[]? nativeBuild = operation == "--installer-begin-upgrade" && HasDesktopPayload ? ReadInstallerBuild() : null;
                if (operation == "--installer-begin-upgrade" && NativeStandby.Trial && SupportServiceRegistration.HasStandby)
                    RestoreBeforeTrialRefresh();
                using var held = AcquireUpdateLock(TimeSpan.FromSeconds(30));
                if (operation == "--installer-begin-upgrade")
                {
                    Arm(pid, null, nativeBuild);
                    try
                    {
                        // The independent task can now restore both slots. Setup
                        // never writes this file again, even after a timeout.
                        string next = ApplicationExecutable + ".upgrade";
                        CopyDurable(Worker, next);
                        var pending = Current!;
                        Verify(next, pending.Candidate, pending.Publisher);
                        StopKnownApplicationProcesses();
                        StopExistingService();
                        UpdateTrial.Replace(next, ApplicationExecutable);
                        if (nativeBuild != null) InstallDesktopSlot(pending, nativeBuild);
                    }
                    catch { Abort(Current!); throw; }
                }
                else
                {
                    if (Current is not { TransactionId: null } record || record.Owner != pid ||
                        record.OwnerStart <= 0 || OwnerStart(record) != record.OwnerStart ||
                        !UpdatePolicy.FixedHexEquals(Digest(Environment.ProcessPath!), record.Candidate))
                        throw new InvalidOperationException("Installer no longer owns this upgrade.");
                    if (operation == "--installer-commit-upgrade")
                    {
                        var installed = CheckCandidate(null);
                        if (record.Desktop != null) VerifyDesktopSlot(record);
                        if (record.PreviousUpdater != null) InstallStandby(record);
                        if (record.Desktop != null)
                        {
                            VerifyTrialRegistration(record);
                            SwitchTrialStartLink(record, restore: false);
                        }
                        Finish(record);
                        installed.Save(InstalledImages.RecordPath);
                    }
                    else Abort(record);
                }
                return 0;
            }
            catch (DesktopBusyException ex) { TryWriteMaintenanceError("upgrade-guard-error.txt", ex); return 9; }
            catch (Exception ex) { TryWriteMaintenanceError("upgrade-guard-error.txt", ex); return 2; }
        }

        // The broker's Completed journal is authoritative if power fails between
        // its durable decision and publishing the last-known-good slot.
        internal static void CompleteRemote(string transactionId)
        {
            if (Current is { } record && record.TransactionId == transactionId) Finish(record);
        }

        private static void Finish(GuardedRelease record)
        {
            var old = File.Exists(LastGood) ? Read<GuardedRelease>(LastGood) : null;
            UpdateTrial.Replace(UpdateTrial.Marker, LastGood);
            RecoveryTask(false);
            if (old != null && old.Id != record.Id) Discard(old);
        }

        private static void Discard(GuardedRelease record)
        {
            foreach (string name in new[] { "app", "service", "config", "receipt", "build", "updater" })
                try { DeleteIfExists(Backup(record.Id, name)); } catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); }
        }

        internal static void AbortRemote(string transactionId)
        {
            if (Current is { } record && record.TransactionId == transactionId) Abort(record);
        }

        private static void Abort(GuardedRelease record)
        {
            UpdateTrial.Write(UpdateTrial.Marker, record with { Abort = true });
            RecoveryTask(true);
        }

        internal static int Recover()
        {
            if (!Native.IsElevated() || !PathsEqual(Environment.ProcessPath!, Worker)) return 3;
            try
            {
                using var held = AcquireUpdateLock(TimeSpan.FromSeconds(35));
                if (Current is not { } record) { RecoveryTask(false); return 0; }
#if RD_NATIVE_DESKTOP
                using var native = new NativeInstall();
#endif
                var remote = record.TransactionId == null ? null : PrivilegedUpdateManager.ReadTransaction(record.TransactionId);
                var decision = Decide(record, remote?.State == UpdateTransactionState.Completed);
                if (decision == Decision.Finish) { Finish(record); return 0; }
                if (decision == Decision.Wait) return 0;
                UpdateTrial.Write(UpdateTrial.Marker, record with { Abort = true });
                // Validate both slots before disturbing a still-running process.
                Verify(Backup(record.Id, "app"), record.Application, record.Publisher);
                Verify(Backup(record.Id, "service"), record.Service, record.Publisher);
                var config = Read<SupportConfiguration>(Backup(record.Id, "config"));
                if (config.PublisherThumbprint != record.Publisher || !PathsEqual(config.RegisteredApplicationPath, ApplicationExecutable))
                    throw new InvalidDataException("Rollback configuration has changed.");
                var desktopPins = record.Desktop != null ? ValidateDesktopRemoval(record) : null;
                if (record.PreviousUpdater != null)
                {
                    Verify(Backup(record.Id, "updater"), record.PreviousUpdater, record.Publisher);
                    RemoveStandby(record);
                }
                StopExistingService();
                StopKnownApplicationProcesses();
                if (desktopPins != null) RemoveDesktopSlot(record, desktopPins);
                Restore("app", ApplicationExecutable);
                Restore("service", ServiceExecutable);
                WriteConfiguration(config);
                if (File.Exists(Backup(record.Id, "receipt"))) Restore("receipt", ProvisioningReceiptPath);
                if (File.Exists(Backup(record.Id, "build"))) Restore("build", BuildInfo);
                if (remote != null) PrivilegedUpdateManager.RecordRollback(remote);
                ConfigureService();
                RunSc(true, "start", ServiceName);
                WaitForServiceReady();
                VerifyServicePipe();
                if (record.PreviousUpdater != null)
                {
                    new InstalledImages(UpdatePolicy.ReleaseVersion(config.ServiceVersion).ToString(3),
                        record.Application, record.Publisher,
                        Verify(ApplicationExecutable, record.Application, record.Publisher),
                        Verify(ServiceExecutable, record.Service, record.Publisher)).Save(InstalledImages.RecordPath);
                    SwitchTrialStartLink(record, restore: true);
                    if (File.Exists(LastGood) && Read<GuardedRelease>(LastGood).Id == record.Id) DeleteIfExists(LastGood);
                }
                UpdateTrial.Replace(UpdateTrial.Marker, Path.Combine(InstallDirectory, "rolled-back.json"));
                if (record.PreviousUpdater != null)
                {
                    // Report the restored version without moving its scheduled check.
                    try
                    {
                        using var updater = new ServiceController(WindowsFeed.ServiceName);
                        if (IsRegisteredUpdater(Updater) && File.Exists(WindowsFeed.Enrolled))
                            updater.ExecuteCommand(WindowsFeed.CheckNowCommand);
                    }
                    catch (Exception ex) { Trace.WriteLine("Rollback receipt refresh deferred: " + ex.GetType().Name); }
                }
                if (record.Relaunch)
                {
                    var console = InteractiveProcessLauncher.ConsoleSession();
                    if (console.Id > 0 && console.UserSid == config.RegisteredUserSid)
                        InteractiveProcessLauncher.Start(console.Id, config.RegisteredUserSid,
                            ApplicationExecutable, ["--startup"], ProductDirectory);
                }
                RecoveryTask(false);
                Discard(record);
                return 0;

                void Restore(string name, string path)
                {
                    string temp = path + ".restore";
                    CopyDurable(Backup(record.Id, name), temp);
                    UpdateTrial.Replace(temp, path);
                }
            }
            catch (Exception ex) { TryWriteMaintenanceError("upgrade-recovery-error.txt", ex); return 2; }
        }
    }
}
