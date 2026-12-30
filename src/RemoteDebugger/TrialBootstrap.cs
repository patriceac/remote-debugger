#if RD_TRIAL_BOOTSTRAP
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
            if (args is not ["--installer-begin-upgrade", var owner] || !int.TryParse(owner, out int pid) ||
                !Native.IsElevated() || SupportServiceRegistration.HasStandby ||
                !SupportInstaller.UpdateGuard.TrialHost(Environment.MachineName,
                    UpdatePolicy.ReleaseVersion(System.Diagnostics.FileVersionInfo.GetVersionInfo(SupportPlatformPaths.ApplicationExecutable).FileVersion),
                    false, NativeStandby.Busy))
                return 3;
            var updater = Pin("TrialReceiverUpdater");
            if (!UpdatePolicy.FixedHexEquals(updater, File.ReadAllText(WindowsFeed.Enrolled)) ||
                !UpdatePolicy.FixedHexEquals(updater, File.ReadAllText(WindowsFeed.Identity))) return 4;
            return SupportInstaller.UpdateGuard.Installer(args[0], pid);
        }
        catch (Exception) { return 2; }
    }
}
#endif
