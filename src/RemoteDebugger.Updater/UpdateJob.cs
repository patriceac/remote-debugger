#if NATIVE_UPDATE_JOB
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Security.Principal;

namespace RemoteDebugger.Updater;

// Only the signed native updater runs this single transaction. Its pinned
// helper has no general command, device, destination, or endpoint argument.
internal static class UpdateJob
{
    public static async Task<int> Main(string[] args)
    {
        if (args is not ["recover" or "check" or "check-recovered" or "maintenance"] ||
            !Console.IsInputRedirected || Environment.UserInteractive ||
            !string.Equals(Environment.ProcessPath, Path.Combine(Paths.Install, "RemoteDebugger.UpdateJob.exe"),
                StringComparison.OrdinalIgnoreCase)) return 1;
        using var user = WindowsIdentity.GetCurrent();
        if (!user.IsSystem) return 1;
        PrivilegedPathSafety.RequireUnderNonReparseRoot(Paths.Data, Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
        using var background = BackgroundWork.ForProcess();
        var stop = new CancellationTokenSource();
        // The parent closes the pipe when SCM stops it or if it exits.
        _ = Task.Run(() =>
        {
            try { Console.OpenStandardInput().ReadByte(); }
            finally { stop.Cancel(); }
        });
        bool maintenance = args[0] == "maintenance";
        try
        {
            using var publisher = new X509Certificate2(X509Certificate.CreateFromSignedFile(Path.Combine(Paths.Install, WindowsFeed.FileName)));
            string pin = publisher.GetCertHashString(HashAlgorithmName.SHA256);
            AuthenticodeVerifier.VerifyPinnedTrusted(Environment.ProcessPath!, pin);
            var installer = new ReleaseInstaller(pin);
            // A damaged journal must not prevent a separately signed repair.
            bool restored = !maintenance && installer.Recover();
            using var identity = maintenance
                ? new X509Certificate2(Path.Combine(Paths.Data, "feed.pfx"), (string?)null, X509KeyStorageFlags.EphemeralKeySet)
                : ReleaseFeed.LoadIdentity();
            if (args[0] == "recover") return restored ? 10 : 0;
            string target = identity.GetCertHashString(HashAlgorithmName.SHA256);
            if (!File.Exists(WindowsFeed.Enrolled) || File.ReadAllText(WindowsFeed.Enrolled) != target ||
                File.Exists(Path.Combine(Paths.Install, "removing"))) return 12;

            var feed = new ReleaseFeed(identity);
            if (maintenance)
            {
                // Re-read live orders and re-verify the administrator's signature and target.
                var delay = await new MaintenancePoller().PollAsync(feed, target, stop.Token);
                return delay < TimeSpan.FromMinutes(1) ? 11 : 0;
            }
            using var service = new UpdateService();
            await service.PollAsync(feed, installer, publisher, pin, restored || args[0] == "check-recovered", stop.Token);
            return 0;
        }
        catch (OperationCanceledException) when (stop.IsCancellationRequested) { return 1; }
        catch (Exception ex)
        {
            Durable.Write(Path.Combine(Paths.Install, maintenance ? "maintenance-error.json" : "error.json"), new
                { at = DateTimeOffset.UtcNow, error = ex.GetType().Name, code = (ex as HttpRequestException)?.StatusCode, ex.HResult });
            return 2;
        }
    }
}
#endif
