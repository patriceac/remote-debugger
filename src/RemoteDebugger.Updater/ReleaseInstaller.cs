using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using System.ServiceProcess;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;
using RemoteDebugger.Core;

namespace RemoteDebugger.Updater;

// Only the updater can write this journal. It never contains executable paths
// or arguments. The previous slot remains intact while a new slot is prepared.
internal sealed class ReleaseJournal(string root, string data, params string[] targets)
{
    internal sealed record Entry(string Version, string Sha256, int Slot, bool Restart, bool Relaunch, string?[] Hashes, string? HeldBackSha256 = null);
    private string Pending => Path.Combine(root, "applying.json");
    private string Installed => Path.Combine(root, "installed.json");
    private string Failed => Path.Combine(root, "failed.json");
    private string Backup(int slot, int index) =>
        PrivilegedPathSafety.RequireUnderNonReparseRoot(Path.Combine(data, $"rollback-{slot}-{index}"), data);
    private static Entry? Read(string path) => !File.Exists(path) ? null :
        JsonSerializer.Deserialize<Entry>(File.ReadAllBytes(path), Durable.Json) ?? throw new InvalidDataException("Invalid update record.");
    internal Entry? Current => Read(Pending);
    internal Entry? Previous => Read(Installed);
    internal string? FailedSha256 => Read(Failed)?.Sha256;

    internal void QuarantineDamagedDecisions()
    {
        foreach (string path in new[] { Installed, Failed })
        {
            try
            {
                if (Read(path) is not { } entry || (Version.TryParse(entry.Version, out var version) && version.Build >= 0 &&
                    entry.Sha256 is { Length: 64 } && entry.Sha256.All(char.IsAsciiHexDigitUpper))) continue;
            }
            catch (Exception ex) when (ex is JsonException or InvalidDataException) { }
            Durable.Replace(path, Path.Combine(data, Path.GetFileName(path) + ".damaged"));
        }
    }

    internal (string App, string Service, string Hash) RollbackPair(string version, string sha256)
    {
        if (Previous is not { Slot: 0 or 1, Hashes: [string hash, string second, ..] } last ||
            last.Version != version || last.Sha256 != sha256 || hash != second || hash == sha256)
            throw new InvalidDataException("No matching rollback pair for this release.");
        string app = Backup(last.Slot, 0), service = Backup(last.Slot, 1);
        if (Package.Hash(app) != hash || Package.Hash(service) != hash)
            throw new InvalidDataException("Damaged rollback pair.");
        return (app, service, hash);
    }

    internal void Begin(string version, string sha256, bool restart, bool relaunch,
        string? heldBack = null, bool repair = false)
    {
        if (File.Exists(Pending))
        {
            if (!repair) throw new InvalidOperationException("An interrupted release must be recovered first.");
            // A damaged rollback slot must not permanently block an explicitly authorized forward repair.
            Durable.Copy(Pending, Path.Combine(data, "interrupted.json"));
        }
        int slot = Previous?.Slot == 0 ? 1 : 0;
        var hashes = new string?[targets.Length];
        for (int i = 0; i < targets.Length; i++)
        {
            if (!File.Exists(targets[i])) continue;
            string copy = Backup(slot, i);
            Durable.Copy(targets[i], copy);
            hashes[i] = Package.Hash(copy);
            if (hashes[i] != Package.Hash(targets[i])) throw new IOException("Rollback copy did not verify.");
        }
        Durable.Write(Pending, new Entry(version, sha256, slot, restart, relaunch, hashes, heldBack));
    }

    internal void Commit()
    {
        var next = Current ?? throw new InvalidOperationException("Missing release decision.");
        if (next.Sha256 == FailedSha256) File.Delete(Failed);
        // Repairing in place must not replace the only prior release with a copy of the broken one.
        if (next.HeldBackSha256 == null && Previous is { } last && last.Version == next.Version && last.Sha256 == next.Sha256)
            File.Delete(Pending);
        else Durable.Replace(Pending, Installed);
    }
    internal void DeferBeforeSwap() => File.Delete(Pending);
    internal bool Unchanged(Entry entry) => targets.Select(path => File.Exists(path) ? Package.Hash(path) : null)
        .SequenceEqual(entry.Hashes);

    internal static void ReplaceTarget(string tmp, string target, string? registeredSid = null)
    {
        // The installer protects platform.json more tightly than its parent.
        // Keep explicit permissions across both the swap and any restoration.
        if (File.Exists(target))
        {
            var permissions = new FileInfo(target).GetAccessControl(AccessControlSections.Access);
            if (permissions.AreAccessRulesProtected)
            {
                permissions.SetAccessRuleProtection(true, true);
                new FileInfo(tmp).SetAccessControl(permissions);
            }
        }
        else if (registeredSid != null)
        {
            var permissions = new FileSecurity();
            permissions.SetAccessRuleProtection(true, false);
            foreach (var owner in new[] { WellKnownSidType.LocalSystemSid, WellKnownSidType.BuiltinAdministratorsSid })
                permissions.AddAccessRule(new(new SecurityIdentifier(owner, null), FileSystemRights.FullControl, AccessControlType.Allow));
            permissions.AddAccessRule(new(new SecurityIdentifier(registeredSid), FileSystemRights.Read, AccessControlType.Allow));
            new FileInfo(tmp).SetAccessControl(permissions);
        }
        Durable.Replace(tmp, target);
    }

    internal void Restore(Entry entry)
    {
        if (entry.Slot is not (0 or 1) || entry.Hashes.Length != targets.Length)
            throw new InvalidDataException("Invalid rollback slot.");
        for (int i = 0; i < targets.Length; i++)
            if (entry.Hashes[i] is { } hash && Package.Hash(Backup(entry.Slot, i)) != hash)
                throw new InvalidDataException("Damaged rollback copy.");
        for (int i = 0; i < targets.Length; i++)
        {
            if (entry.Hashes[i] == null) { File.Delete(targets[i]); continue; }
            if (File.Exists(targets[i]) && Package.Hash(targets[i]) == entry.Hashes[i]) continue;
            // Write alongside the destination so it inherits the correct access rules.
            string tmp = targets[i] + ".restore";
            Durable.Copy(Backup(entry.Slot, i), tmp);
            ReplaceTarget(tmp, targets[i]);
        }
        Durable.Replace(Pending, Failed);
    }
}

internal sealed partial class ReleaseInstaller(string publisher)
{
    private static readonly string Build = Path.Combine(Paths.Product, "build-info.json");
    private readonly ReleaseJournal journal = new(Paths.Install, Paths.Data, Paths.Application, Paths.Service, Paths.Configuration, Build);
    internal string? FailedSha256 => journal.FailedSha256;
    internal (string Version, string Sha256)? LastInstalled => journal.Previous is { } last ? (last.Version, last.Sha256) : null;

    private static FileStream Lock()
    {
        foreach (var path in new[] { Paths.Lock, Paths.Data, Paths.Application, Paths.Service, Build })
            PrivilegedPathSafety.RequireUnderNonReparseRoot(path, Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
        PrivilegedPathSafety.RequireUnderNonReparseRoot(Paths.Configuration, Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData));
        return new FileStream(Paths.Lock, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
    }

    private static bool SupportActiveOrRemoving()
    {
        if (File.Exists(Path.Combine(Paths.Install, "removing"))) return true;
        if (EventWaitHandle.TryOpenExisting(WindowsFeed.SessionEvent, out var active))
            using (active) if (active.WaitOne(0)) return true;
        return false;
    }

    internal static bool Busy(bool retire = false)
    {
        if (SupportActiveOrRemoving() || File.Exists(Path.Combine(Paths.Product, "Support", "pending-update.json"))) return true;
        string transactions = Path.Combine(Path.GetDirectoryName(Paths.Configuration)!, "transactions");
        return Directory.Exists(transactions) && Directory.EnumerateFiles(transactions, "*.json").Any(path => LegacyBusy(path, Paths.Application, retire));
    }

    internal static bool LegacyBusy(string path, string? application = null, bool retire = false)
    {
        try
        {
            using var document = JsonDocument.Parse(File.ReadAllBytes(path));
            var record = document.RootElement;
            if (Enum.TryParse<UpdateTransactionState>(record.GetProperty("state").ToString(), out var state) && Enum.IsDefined(state))
            {
                if (state is UpdateTransactionState.Completed or UpdateTransactionState.RolledBack or
                    UpdateTransactionState.Cancelled or UpdateTransactionState.Failed) return false;
                if (state == UpdateTransactionState.RunningPendingRemoteHealth)
                    return !LegacyUpdateHistory.Superseded(path, application ?? Paths.Application, retire);
                if (state is not UpdateTransactionState.Staged) return true;
                int id = record.GetProperty("clientProcessId").GetInt32();
                long started = record.GetProperty("clientStartTicks").GetInt64();
                try
                {
                    using var owner = Process.GetProcessById(id);
                    return owner.StartTime.ToUniversalTime().Ticks == started;
                }
                catch (ArgumentException) { return false; }
            }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException or KeyNotFoundException
            or InvalidOperationException or FormatException or Win32Exception) { }
        // A damaged record is inconclusive for one full legacy update window.
        // The separate live recovery marker remains an unconditional veto.
        return File.GetLastWriteTimeUtc(path) >= DateTime.UtcNow.AddMinutes(-20);
    }

    private JsonObject Configuration()
    {
        // The last provisioned configuration survives an unreadable broker profile.
        foreach (string file in new[] { Paths.Configuration, Path.Combine(Paths.Data, "platform.json") })
        {
            try
            {
                if (JsonNode.Parse(File.ReadAllBytes(file)) is JsonObject config &&
                    string.Equals(config["registeredApplicationPath"]?.ToString(), Paths.Application, StringComparison.OrdinalIgnoreCase) &&
                    config["publisherThumbprint"]?.ToString() == publisher && config["protocolVersion"]?.ToString() == "1" &&
                    config["registeredUserSid"]?.ToString() is { Length: > 0 } sid && new SecurityIdentifier(sid).Value == sid)
                    return config;
            }
            catch (Exception ex) when (ex is IOException or JsonException or ArgumentException) { }
        }
        throw new InvalidDataException("No protected support registration is available.");
    }

    internal string Apply(string stagedPath, string version, string sha256) =>
        Install(stagedPath, version, sha256, Operation.Update);

    private string Install(string stagedPath, string version, string sha256, Operation operation)
    {
        FileStream held;
        try { held = Lock(); }
        catch (IOException ex) when ((ex.HResult & 0xFFFF) == 32) { return "deferred"; }
        using var guard = held;
        bool repair = operation == Operation.Repair;
        if ((!repair && journal.Current != null) || (operation == Operation.Update && IsBlocked(sha256)) ||
            (repair ? SupportActiveOrRemoving() : Busy(retire: true))) return "deferred";
        string? heldBack = null;
        if (operation == Operation.Rollback)
        {
            heldBack = sha256;
            (stagedPath, version, sha256) = RollbackSource(version, sha256);
        }
        else PrivilegedPathSafety.RequireUnderNonReparseRoot(stagedPath, Paths.Data);
        using var source = File.OpenRead(stagedPath);
        Package.Verify(stagedPath, version, sha256, publisher);
        // Ordinary swaps leave the native receiver in place. Only the local
        // installer can restore the full pre-standby installation.
        if (SupportServiceRegistration.HasStandby &&
            !SupportServiceRegistration.SupportsStandby(FileVersionInfo.GetVersionInfo(stagedPath).Comments))
            throw new InvalidDataException("This release cannot use the installed standby receiver.");
        var config = Configuration();
        var next = UpdatePolicy.ReleaseVersion(version);
        string[] images = [Paths.Application, Paths.Service];
        if (repair) CheckRepair(version, sha256, config);
        if (operation == Operation.Update)
        {
            if (LastInstalled is { } last && next <= UpdatePolicy.ReleaseVersion(last.Version)) return "deferred";
            foreach (string file in images)
                if (Trusted(file) && next <= UpdatePolicy.ReleaseVersion(FileVersionInfo.GetVersionInfo(file).FileVersion)) return "deferred";
        }
        using var broker = new ServiceController(SupportServiceRegistration.Name);
        bool relaunch = Desktop(false) || StartsAtSignIn(config);
        try
        {
            // Reserve and verify both images before disturbing a running desktop.
            FileStream Stage(string file)
            {
                string tmp = PrivilegedPathSafety.RequireUnderNonReparseRoot(file + ".upgrade", Paths.Product);
                Durable.Copy(stagedPath, tmp);
                // Pin the verified name until a reader that allows the rename owns the same file.
                using var pinned = File.OpenRead(tmp);
                Package.Verify(tmp, version, sha256, publisher);
                return File.Open(tmp, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete);
            }
            using var application = Stage(Paths.Application);
            using var service = Stage(Paths.Service);
            if (repair && !PrepareRepair()) return "deferred";
            journal.Begin(version, sha256, BrokerRunning(broker), relaunch, heldBack, repair);
            if (Busy()) { journal.DeferBeforeSwap(); return "deferred"; }
            try
            {
                Stop(broker);
                Desktop(true);
                foreach (string file in images) ReleaseJournal.ReplaceTarget(file + ".upgrade", file);
                config["serviceVersion"] = next.ToString();
                Durable.Write(Paths.Configuration + ".upgrade", config);
                ReleaseJournal.ReplaceTarget(Paths.Configuration + ".upgrade", Paths.Configuration, config["registeredUserSid"]!.ToString());
                string? sourceCommit = FileVersionInfo.GetVersionInfo(stagedPath).ProductVersion?.Split('+').ElementAtOrDefault(1);
                Durable.Write(Build, new { version, sourceCommit, executableSha256 = sha256 });
                if (repair) SupportServiceRegistration.Configure(config["registeredUserSid"]!.ToString());
                Start(broker);
                journal.Commit();
            }
            catch
            {
                // Windows permits a rename from an open image but not a rollback over it.
                application.Dispose();
                service.Dispose();
                Restore(broker, journal.Current!);
                throw;
            }
            // Renaming changes the stamp. Only publish the committed, still write-locked pair.
            new InstalledImages(version, sha256, publisher, PollHash.Capture(application), PollHash.Capture(service))
                .Save(InstalledImages.RecordPath);
        }
        finally
        {
            foreach (string file in images) File.Delete(file + ".upgrade");
        }
        if (relaunch) Relaunch(config);
        return operation == Operation.Rollback ? "rolledBack" : "installed";
    }

    internal bool Recover()
    {
        if (journal.Current == null) return false;
        using var guard = Lock();
        if (journal.Current is not { } entry) return false;
        if (Busy()) throw new IOException("Update recovery postponed while the installation is in use.");
        using var broker = new ServiceController(SupportServiceRegistration.Name);
        Restore(broker, entry);
        return true;
    }

    private void Restore(ServiceController broker, ReleaseJournal.Entry entry)
    {
        // A failure while stopping an unhealthy broker may have left every
        // target untouched. Never let that broker block the next release.
        if (!journal.Unchanged(entry))
        {
            Stop(broker);
            Desktop(true);
        }
        journal.Restore(entry);
        // A broken previous broker must not prevent a later forward fix.
        try { if (entry.Restart && broker.Status == ServiceControllerStatus.Stopped && Trusted(Paths.Service)) Start(broker); }
        catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); }
        try { if (entry.Relaunch && Trusted(Paths.Application)) Relaunch(Configuration()); }
        catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); }
    }

    private bool Trusted(string file)
    {
        try
        {
            AuthenticodeVerifier.VerifyPinnedTrusted(file, publisher);
            return FileVersionInfo.GetVersionInfo(file) is { ProductName: "RemoteDebugger", OriginalFilename: "RemoteDebugger.dll" };
        }
        catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); return false; }
    }

    private static void Stop(ServiceController broker)
    {
        if (!BrokerRunning(broker)) return;
        RequireBrokerRegistration();
        try
        {
            if (broker.Status != ServiceControllerStatus.StopPending) broker.Stop(false);
            broker.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(45));
        }
        catch (Exception ex) when (ex is InvalidOperationException or Win32Exception or System.ServiceProcess.TimeoutException)
        {
            // A hung broker may stop accepting SCM controls. Pin the process
            // and recheck SCM ownership. Never target helpers or service hosts.
            broker.Refresh();
            if (broker.Status == ServiceControllerStatus.Stopped) return;
            int pid = BrokerProcess(broker);
            if (pid <= 0 || Busy()) throw;
            using var process = Process.GetProcessById(pid);
            _ = process.SafeHandle;
            if (process.SessionId != 0 || !string.Equals(process.MainModule?.FileName, Paths.Service, StringComparison.OrdinalIgnoreCase) ||
                BrokerProcess(broker) != pid) throw;
            process.Kill();
            broker.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(15));
        }
    }

    private static int BrokerProcess(ServiceController broker)
    {
        using var handle = broker.ServiceHandle;
        return QueryServiceStatusEx(handle, 0, out var status, Marshal.SizeOf<ServiceStatus>(), out _) &&
            status.Type == ServiceType.Win32OwnProcess ? status.ProcessId : 0;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ServiceStatus
    {
        public ServiceType Type;
        public int State, Controls, ExitCode, SpecificCode, Checkpoint, Hint, ProcessId, Flags;
    }
    [DllImport("advapi32.dll")]
    private static extern bool QueryServiceStatusEx(SafeHandle handle, int level, out ServiceStatus status, int size, out int needed);

    private static void Start(ServiceController broker)
    {
        RequireBrokerRegistration();
        broker.Refresh();
        broker.Start();
        broker.WaitForStatus(ServiceControllerStatus.Running, TimeSpan.FromSeconds(60));
        using var process = Process.GetProcessById(BrokerProcess(broker));
        if (process.SessionId != 0 || !string.Equals(process.MainModule?.FileName, Paths.Service, StringComparison.OrdinalIgnoreCase))
            throw new UnauthorizedAccessException("Unexpected running support service.");
    }

    private static bool Desktop(bool stop)
    {
        bool running = false;
        foreach (var process in Process.GetProcessesByName("RemoteDebugger"))
        using (process)
        {
            try
            {
                _ = process.SafeHandle; // Pin this process through the path check and stop.
                if (!string.Equals(process.MainModule?.FileName, Paths.Application, StringComparison.OrdinalIgnoreCase)) continue;
                running = true;
                if (!stop) continue;
                if (!process.CloseMainWindow() || !process.WaitForExit(3000)) process.Kill();
                if (!process.WaitForExit(10000)) throw new IOException("The desktop application is still running.");
            }
            catch (Exception ex) when (ex is InvalidOperationException or Win32Exception) { Trace.WriteLine(ex.GetType().Name); }
        }
        return running;
    }

    private static bool StartsAtSignIn(JsonObject config)
    {
        string key = @"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\" + config["registeredUserSid"];
        return Registry.GetValue(key, "ProfileImagePath", null) is string profile &&
            File.Exists(Path.Combine(profile, @"AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\Remote Debugger.lnk"));
    }

    private static void Relaunch(JsonObject registration)
    {
        uint session = WTSGetActiveConsoleSessionId();
        if (session is 0 or uint.MaxValue || !WTSQueryUserToken(session, out var token)) return;
        using (token)
        using (var user = new WindowsIdentity(token.DangerousGetHandle()))
        {
            if (user.User?.Value != registration["registeredUserSid"]?.ToString() ||
                !CreateEnvironmentBlock(out nint environment, token, false)) return;
            try
            {
                const uint createUnicodeEnvironment = 0x400;
                var startup = new Startup { Size = Marshal.SizeOf<Startup>(), Desktop = @"winsta0\default" };
                if (CreateProcessAsUser(token, Paths.Application, new StringBuilder($"\"{Paths.Application}\" --startup"),
                    0, 0, false, createUnicodeEnvironment | (uint)ProcessPriorityClass.Normal, environment, Paths.Product, ref startup, out var process))
                { CloseHandle(process.Thread); CloseHandle(process.Process); }
            }
            finally { DestroyEnvironmentBlock(environment); }
        }
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct Startup
    {
        public int Size;
        public nint Reserved;
        public string Desktop;
        public nint Title;
        public int X, Y, Width, Height, Columns, Rows, Attributes, Flags;
        public short Show, ReservedSize;
        public nint Reserved2, Input, Output, Error;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInfo { public nint Process, Thread; public uint Id, ThreadId; }
    [DllImport("kernel32.dll")] private static extern uint WTSGetActiveConsoleSessionId();
    [DllImport("wtsapi32.dll")] private static extern bool WTSQueryUserToken(uint sessionId, out SafeAccessTokenHandle token);
    [DllImport("userenv.dll")] private static extern bool CreateEnvironmentBlock(out nint environment, SafeAccessTokenHandle token, bool inherit);
    [DllImport("userenv.dll")] private static extern bool DestroyEnvironmentBlock(nint environment);
    [DllImport("kernel32.dll")] private static extern bool CloseHandle(nint handle);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
    private static extern bool CreateProcessAsUser(SafeAccessTokenHandle token, string app, StringBuilder command, nint processSecurity,
        nint threadSecurity, bool inheritHandles, uint flags, nint environment, string directory, ref Startup startup, out ProcessInfo process);
}
