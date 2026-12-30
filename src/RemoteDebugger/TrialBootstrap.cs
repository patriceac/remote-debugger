#if RD_TRIAL_BOOTSTRAP
using System.Diagnostics;
using System.Reflection;
using System.Security.Cryptography;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Setup-only entry point. Commit, recovery and runtime all use the original signed trial image.
internal static class TrialBootstrap
{
    private static string Pin(string name) => typeof(TrialBootstrap).Assembly
        .GetCustomAttributes<AssemblyMetadataAttribute>().Single(x => x.Key == name).Value
        ?? throw new InvalidDataException("Missing trial pin.");

    internal static string Candidate() => Path.Combine(AppContext.BaseDirectory, "RemoteDebugger-InstallerHelper.exe");

    internal static void VerifyPayload(string digest)
    {
        if (!UpdatePolicy.FixedHexEquals(Pin("TrialPayload"), digest))
            throw new InvalidDataException("Unexpected trial image.");
    }

    public static int Main(string[] args)
    {
        try
        {
            if (args is ["--verify-payload"])
            {
                using var file = File.OpenRead(Candidate());
                VerifyPayload(Convert.ToHexString(SHA256.HashData(file)));
                UpdatePolicy.ValidateSha256(Pin("TrialReceiverUpdater"), "receiver updater");
                return 0;
            }
            if (args is ["--verify-desktop"])
            {
                if (!Environment.UserInteractive || Native.IsElevated()) return 3;
                using var image = File.OpenRead(SupportPlatformPaths.ApplicationExecutable);
                VerifyPayload(Convert.ToHexString(SHA256.HashData(image)));
                using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(90));
                return SupportInstaller.CheckDesktopUpgradeAsync(Vault.DefaultRoot, null, timeout.Token).GetAwaiter().GetResult();
            }
            if (args is not ["--installer-begin-upgrade" or "--verify-machine", var owner] || !int.TryParse(owner, out int pid) ||
                !Native.IsElevated() || SupportServiceRegistration.HasStandby || NativeStandby.Busy ||
                !Environment.MachineName.Equals("PC-YOLANDE2", StringComparison.OrdinalIgnoreCase))
                return 3;
            var updater = Pin("TrialReceiverUpdater");
            if (!UpdatePolicy.FixedHexEquals(updater, File.ReadAllText(WindowsFeed.Enrolled)) ||
                !UpdatePolicy.FixedHexEquals(updater, File.ReadAllText(WindowsFeed.Identity))) return 4;
            if (args[0] == "--verify-machine")
            {
                SupportInstaller.UpdateGuard.VerifyReceiverSetup(pid);
                return 0;
            }
            if (!SupportInstaller.UpdateGuard.TrialHost(Environment.MachineName,
                UpdatePolicy.ReleaseVersion(FileVersionInfo.GetVersionInfo(SupportPlatformPaths.ApplicationExecutable).FileVersion),
                false, NativeStandby.Busy)) return 3;
            return SupportInstaller.UpdateGuard.Installer(args[0], pid);
        }
        catch (Exception) { return 2; }
    }
}

internal static partial class SupportInstaller
{
    internal static partial class UpdateGuard
    {
        internal static void VerifyReceiverSetup(int pid)
        {
            using var held = AcquireUpdateLock(TimeSpan.FromSeconds(30));
            if (Current is not { TransactionId: null, PreviousUpdater: not null } record || record.Owner != pid)
                throw new InvalidOperationException("Missing local trial transaction.");
            TrialBootstrap.VerifyPayload(record.Candidate);
            CheckCandidate(null);
            using var broker = Process.GetProcessesByName("RemoteDebugger.Support").Single(p => p.SessionId == 0);
            // SCM verifies the running PID, service account, binary and arguments.
            ServiceProcessIdentity.VerifyRunningService(broker.Id);
            using var image = ConsoleShareBroker.OpenInteractiveApplication(record.Publisher);
        }
    }
}
#endif
