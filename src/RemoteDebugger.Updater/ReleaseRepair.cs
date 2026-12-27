using System.ComponentModel;
using System.Diagnostics;
using System.ServiceProcess;
using System.Text.Json;
using System.Text.Json.Nodes;
using Microsoft.Win32;
using RemoteDebugger.Core;

namespace RemoteDebugger.Updater;

internal sealed partial class ReleaseInstaller
{
    private enum Operation { Update, Repair, Rollback }

    internal string? HeldBackSha256 => journal.Previous?.HeldBackSha256;
    internal bool IsBlocked(string hash) => hash == HeldBackSha256 || hash == FailedSha256;

    // These are reached only for an authenticated, device-bound maintenance order.
    // The controller can identify the current release, never a path or an older target.
    internal string Repair(string staged, string version, string sha256) =>
        Install(staged, version, sha256, Operation.Repair);

    internal string Rollback(string version, string sha256) =>
        Install(string.Empty, version, sha256, Operation.Rollback);

    private (string Path, string Version, string Hash) RollbackSource(string version, string sha256)
    {
        // A later supervised install may have superseded the journal. Never roll it back.
        foreach (string file in new[] { Paths.Application, Paths.Service })
            Package.Verify(file, version, sha256, publisher);
        var last = journal.Previous;
        // A matching journal always wins. A missing or tampered backup must not
        // silently select another release. Before enrollment only the installer had a slot.
        bool supervised = last == null || UpdatePolicy.ReleaseVersion(last.Version) < UpdatePolicy.ReleaseVersion(version) ||
            (last.Version == version && last.Sha256 == sha256 && last.Hashes is [string a, string s, ..] && a == sha256 && s == sha256);
        var (app, service, hash) = supervised
            ? InstallerPair(PrivilegedPathSafety.RequireUnderNonReparseRoot(
                Path.Combine(Paths.Product, "Support", "previous-update.json"), Paths.Product),
                Path.GetDirectoryName(Paths.Configuration)!, sha256, publisher)
            : journal.RollbackPair(version, sha256);
        string previous = UpdatePolicy.ReleaseVersion(FileVersionInfo.GetVersionInfo(app).FileVersion).ToString(3);
        if (UpdatePolicy.ReleaseVersion(previous) >= UpdatePolicy.ReleaseVersion(version))
            throw new InvalidDataException("The saved pair is not an earlier release.");
        foreach (string file in new[] { app, service }) Package.Verify(file, previous, hash, publisher);
        return (app, previous, hash);
    }

    // A supervised installer also retains one previous pair. The record supplies
    // only a validated GUID and digests, never filenames or command arguments.
    private sealed record InstallerBackup(string Id, string Publisher, string Candidate, string Application,
        string Service, bool Abort);

    internal static (string App, string Service, string Hash) InstallerPair(string marker, string state,
        string currentHash, string pin)
    {
        var saved = JsonSerializer.Deserialize<InstallerBackup>(File.ReadAllBytes(marker), Durable.Json);
        if (saved == null || saved.Abort || !Guid.TryParseExact(saved.Id, "N", out _) ||
            saved.Publisher != pin || saved.Candidate != currentHash || saved.Application is not { Length: 64 } ||
            saved.Application != saved.Service || saved.Application == currentHash)
            throw new InvalidDataException("No verified installer backup for the requested release.");
        string Backup(string suffix) => PrivilegedPathSafety.RequireUnderNonReparseRoot(
            Path.Combine(state, "transactions", saved.Id + ".old-" + suffix), state);
        string app = Backup("app"), service = Backup("service");
        if (Package.Hash(app) != saved.Application || Package.Hash(service) != saved.Service)
            throw new InvalidDataException("Damaged installer backup.");
        return (app, service, saved.Application);
    }

    internal static void RequireForwardOrSame(string version, string sha256, string current, string currentHash)
    {
        int comparison = UpdatePolicy.ReleaseVersion(version).CompareTo(UpdatePolicy.ReleaseVersion(current));
        if (comparison < 0 || (comparison == 0 && !UpdatePolicy.FixedHexEquals(sha256, currentHash)))
            throw new InvalidDataException("Repair cannot downgrade or substitute an installed release.");
    }

    private void CheckRepair(string version, string sha256, JsonObject config)
    {
        // A damaged or missing image cannot remove the protected version floor.
        var current = InstalledImages.Load(InstalledImages.RecordPath);
        bool anchored = false;
        void Observe(string number, string hash)
        {
            RequireForwardOrSame(version, sha256, number, hash);
            anchored = true;
        }

        if (current?.Publisher == publisher) Observe(current.Version, current.Sha256);
        journal.QuarantineDamagedDecisions();
        if (journal.Previous is { } last) Observe(last.Version, last.Sha256);
        foreach (string file in new[] { Paths.Application, Paths.Service })
            if (Trusted(file)) Observe(FileVersionInfo.GetVersionInfo(file).FileVersion!, Package.Hash(file));
        if (!anchored)
        {
            using var seed = JsonDocument.Parse(File.ReadAllBytes(Path.Combine(Paths.Data, "baseline.json")));
            Observe(seed.RootElement.GetProperty("version").GetString()!, seed.RootElement.GetProperty("sha256").GetString()!);
        }
        if (Version.TryParse(config["serviceVersion"]?.ToString(), out var registered) &&
            UpdatePolicy.ReleaseVersion(version) < registered)
            throw new InvalidDataException("The provisioned broker is newer than the requested repair.");

        string sid = config["registeredUserSid"]!.ToString();
        string state = Path.GetDirectoryName(Paths.Configuration)!;
        string transactions = PrivilegedPathSafety.RequireUnderNonReparseRoot(Path.Combine(state, "transactions"), state);
        foreach (string path in new[] { Path.GetDirectoryName(Paths.Service)!, state, transactions })
            if (!Directory.Exists(path)) SupportServiceRegistration.SecureDirectory(path, sid, path != transactions);
    }

    // Only the explicit, signed repair may retire an expired decision with no live
    // owner. The installation lock excludes the installer and its recovery task.
    private bool PrepareRepair()
    {
        if (SupportActiveOrRemoving()) return false;
        string marker = Path.Combine(Paths.Product, "Support", "pending-update.json");
        string transactions = Path.Combine(Path.GetDirectoryName(Paths.Configuration)!, "transactions");
        List<string> stale = [];
        if (File.Exists(marker)) stale.Add(marker);
        foreach (string path in Directory.EnumerateFiles(transactions, "*.json"))
            if (LegacyBusy(path, Paths.Application)) stale.Add(path);
        if (stale.Any(path => !CanRetire(path, publisher, DateTimeOffset.UtcNow)) || SupportActiveOrRemoving()) return false;
        foreach (string path in stale) File.Move(path, path + ".superseded", overwrite: true);
        return !Busy(retire: true);
    }

    internal static bool CanRetire(string path, string pin, DateTimeOffset now)
    {
        try
        {
            var cutoff = now.AddMinutes(-20);
            PrivilegedPathSafety.RequireUnderNonReparseRoot(path, Path.GetDirectoryName(path)!);
            if (File.GetLastWriteTimeUtc(path) > cutoff.UtcDateTime) return false;
            using var document = JsonDocument.Parse(File.ReadAllBytes(path));
            var record = document.RootElement;
            bool Expired(string field)
            {
                var time = record.GetProperty(field).GetDateTimeOffset();
                return time != default && time < cutoff;
            }
            if (Path.GetFileName(path) == "pending-update.json")
                return record.GetProperty("publisher").GetString() == pin &&
                    Expired("deadline") &&
                    !Alive("owner", "ownerStart");
            string? id = record.GetProperty("transactionId").GetString();
            if (!Guid.TryParseExact(id, "N", out _) || Path.GetFileNameWithoutExtension(path) != id ||
                record.GetProperty("candidate").GetProperty("signerThumbprint").GetString() != pin ||
                !Expired("reconnectExpiresUtc") || !Expired("updatedUtc") ||
                !Enum.TryParse<UpdateTransactionState>(record.GetProperty("state").ToString(), out var state) ||
                state is not (UpdateTransactionState.Armed or UpdateTransactionState.Replacing or
                    UpdateTransactionState.AwaitingStartupHealth or UpdateTransactionState.RunningPendingRemoteHealth) ||
                Alive("clientProcessId", "clientStartTicks")) return false;
            return !record.TryGetProperty("newProcessId", out var pid) || pid.ValueKind == JsonValueKind.Null ||
                !Alive("newProcessId", "newProcessStartTicks");

            bool Alive(string idField, string ticksField)
            {
                int pid = record.GetProperty(idField).GetInt32();
                if (pid <= 0) return true;
                try
                {
                    using var owner = Process.GetProcessById(pid);
                    long ticks = record.GetProperty(ticksField).GetInt64();
                    return ticks <= 0 || owner.StartTime.ToUniversalTime().Ticks == ticks;
                }
                catch (ArgumentException) { return false; }
            }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException or KeyNotFoundException
            or InvalidOperationException or FormatException or Win32Exception) { return false; }
    }

    private static bool BrokerRunning(ServiceController broker)
    {
        broker.Refresh();
        try { return broker.Status != ServiceControllerStatus.Stopped; }
        catch (InvalidOperationException ex) when (ex.InnerException is Win32Exception { NativeErrorCode: 1060 }) { return false; }
    }

    private static void RequireBrokerRegistration()
    {
        using var entry = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + SupportServiceRegistration.Name);
        if (entry == null || !string.Equals(entry.GetValue("ImagePath", null, RegistryValueOptions.DoNotExpandEnvironmentNames) as string,
                SupportServiceRegistration.Command, StringComparison.OrdinalIgnoreCase) ||
            !string.Equals(entry.GetValue("ObjectName") as string, "LocalSystem", StringComparison.OrdinalIgnoreCase) ||
            entry.GetValue("Type") is not int type || type != (int)ServiceType.Win32OwnProcess)
            throw new UnauthorizedAccessException("Unexpected support service registration.");
    }
}
