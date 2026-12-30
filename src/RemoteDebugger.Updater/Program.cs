using System.Diagnostics;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.ServiceProcess;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger.Updater;

internal sealed class UpdateService : ServiceBase
{
    private readonly CancellationTokenSource stop = new();
    private readonly SemaphoreSlim checkNow = new(0, 1);
    private readonly PollHash application = new(Paths.Application), service = new(Paths.Service);
    private Task? worker;

    public static void Main()
    {
        if (!string.Equals(Environment.ProcessPath, Path.Combine(Paths.Install, WindowsFeed.FileName), StringComparison.OrdinalIgnoreCase))
            return;
        using var background = BackgroundWork.ForProcess();
        Run(new UpdateService { ServiceName = WindowsFeed.ServiceName, CanShutdown = true });
    }

    protected override void OnStart(string[] args) => worker = Task.WhenAll(
        Task.Run(() => RunAsync(stop.Token)), Task.Run(() => new MaintenancePoller().RunAsync(stop.Token)));
    protected override void OnCustomCommand(int command) => SignalCheck(command, checkNow);
    internal static void SignalCheck(int command, SemaphoreSlim wake)
    {
        if (command != WindowsFeed.CheckNowCommand) return;
        try { wake.Release(); } catch (SemaphoreFullException) { } // One pending check is enough.
    }

    protected override void OnShutdown() => OnStop();
    protected override void OnStop()
    {
        stop.Cancel();
        while (worker is { IsCompleted: false })
        {
            RequestAdditionalTime(15000);
            try { worker.Wait(TimeSpan.FromSeconds(8)); } catch (AggregateException) { break; }
        }
    }

    private async Task RunAsync(CancellationToken ct)
    {
        Task<bool> Wait(TimeSpan timeout) => checkNow.WaitAsync(timeout, ct);
        string schedule = Path.Combine(Paths.Install, "next-check.json");
        var uptime = Stopwatch.StartNew();
        int failures = 0;
        bool requested = false;
        while (!ct.IsCancellationRequested)
        {
            DateTimeOffset next;
            try
            {
                PrivilegedPathSafety.RequireUnderNonReparseRoot(Paths.Data, Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
                using var publisher = new X509Certificate2(X509Certificate.CreateFromSignedFile(Environment.ProcessPath!));
                var pin = publisher.GetCertHashString(HashAlgorithmName.SHA256);
                var installer = new ReleaseInstaller(pin);
                // Interrupted installations are recovered locally, even without network or sign-in.
                bool recovered = installer.Recover();
                using var identity = ReleaseFeed.LoadIdentity();
                if (File.Exists(WindowsFeed.Enrolled) &&
                    File.ReadAllText(WindowsFeed.Enrolled) == identity.GetCertHashString(HashAlgorithmName.SHA256))
                {
                    var now = DateTimeOffset.UtcNow;
                    next = recovered ? now : now + RemainingDelay(schedule, now);
                    if (requested || next <= now)
                    {
                        // Only the network check waits. Recovery and local enrollment stay available.
                        if (!requested)
                            requested = await WaitUntilAsync(now + WindowsFeed.StartupDelay(uptime.Elapsed), Wait, () => DateTimeOffset.UtcNow);
                        await PollAndScheduleAsync(schedule, next <= now,
                            () => PollAsync(new ReleaseFeed(identity), installer, publisher, pin, recovered, ct));
                        now = DateTimeOffset.UtcNow;
                        next = now + RemainingDelay(schedule, now);
                    }
                }
                else next = DateTimeOffset.UtcNow.AddSeconds(15);
                failures = 0;
            }
            catch (OperationCanceledException) when (ct.IsCancellationRequested) { break; }
            catch (Exception ex)
            {
                next = DateTimeOffset.UtcNow.AddSeconds(++failures < 3 ? 20 : 180);
                try { Durable.Write(Path.Combine(Paths.Install, "error.json"), new
                    { at = DateTimeOffset.UtcNow, error = ex.GetType().Name, code = (ex as HttpRequestException)?.StatusCode, ex.HResult }); }
                catch (Exception writeError) { Trace.WriteLine(writeError.GetType().Name); }
            }
            requested = await WaitUntilAsync(next, Wait, () => DateTimeOffset.UtcNow) || (requested && failures > 0);
        }
    }

    // Relative Windows waits pause during hibernation. Recheck UTC without reloading keys or contacting the feed.
    internal static async Task<bool> WaitUntilAsync(DateTimeOffset deadline, Func<TimeSpan, Task<bool>> wait, Func<DateTimeOffset> utcNow)
    {
        var slice = TimeSpan.FromMinutes(1);
        while (true)
        {
            var left = deadline - utcNow();
            if (left <= slice) return await wait(left > TimeSpan.Zero ? left : TimeSpan.Zero);
            if (await wait(slice)) return true;
        }
    }

    internal static async Task PollAndScheduleAsync(string schedule, bool due, Func<Task> poll)
    {
        var next = DateTimeOffset.UtcNow + WindowsFeed.CheckInterval;
        await poll();
        // Keep failed checks due for the retry loop. Early manual checks keep the original deadline.
        if (due) Durable.Write(schedule, next);
    }

    internal static TimeSpan RemainingDelay(string schedule, DateTimeOffset now)
    {
        if (!File.Exists(schedule)) return TimeSpan.Zero;
        try
        {
            var remaining = JsonSerializer.Deserialize<DateTimeOffset>(File.ReadAllBytes(schedule)) - now;
            return remaining > TimeSpan.Zero && remaining <= WindowsFeed.CheckInterval ? remaining : TimeSpan.Zero;
        }
        catch (JsonException) { return TimeSpan.Zero; }
    }

    private sealed record Enrollment(string Version, string Sha256);

    internal static IDisposable? TryHoldPower(Func<IDisposable> acquire)
    {
        try { return acquire(); }
        catch (System.ComponentModel.Win32Exception ex) { Trace.WriteLine(ex.Message); return null; }
    }

    internal async Task PollAsync(ReleaseFeed feed, ReleaseInstaller installer, X509Certificate2 publisher,
        string pin, bool recovered, CancellationToken ct)
    {
        var saved = InstalledImages.Load(InstalledImages.RecordPath);
        if (saved?.Publisher != pin) saved = null;
        var baseline = saved;
        if (baseline == null)
        {
            // The private enrollment record remains available if the cache is absent or damaged.
            var seed = JsonSerializer.Deserialize<Enrollment>(File.ReadAllBytes(Path.Combine(Paths.Data, "baseline.json")), Durable.Json)
                ?? throw new InvalidDataException();
            baseline = new(seed.Version, seed.Sha256, pin);
        }
        if (installer.LastInstalled is { } last && (installer.HeldBackSha256 == baseline.Sha256 ||
            UpdatePolicy.ReleaseVersion(last.Version) > UpdatePolicy.ReleaseVersion(baseline.Version) ||
            (last.Version == baseline.Version && last.Sha256 != baseline.Sha256)))
            baseline = new(last.Version, last.Sha256, pin);
        var release = await feed.CheckAsync(publisher, ct);
        string state = recovered ? "recovered" : "ready";
        // A later supervised installer can overtake this service. A damaged
        // installation must still be able to receive the next signed release.
        try
        {
            string hash = application.Read(recovered, baseline.Application, baseline.Sha256);
            if (service.Read(recovered, baseline.Service, baseline.Sha256) != hash) state = "failed";
            else if (hash != baseline.Sha256)
            {
                var version = UpdatePolicy.ReleaseVersion(FileVersionInfo.GetVersionInfo(Paths.Application).FileVersion);
                if (version <= UpdatePolicy.ReleaseVersion(baseline.Version)) state = "failed";
                else
                {
                    Package.Verify(Paths.Application, version.ToString(3), hash, pin);
                    baseline = new(version.ToString(3), hash, pin);
                }
            }
            // Publish only matched, verified pairs, including the first check after recovery.
            if (state != "failed")
            {
                baseline = baseline with { Application = application.Previous, Service = service.Previous };
                if (saved != baseline) baseline.Save(InstalledImages.RecordPath);
            }
        }
        catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); state = "failed"; }
        string staged = Path.Combine(Paths.Data, "candidate.exe");
        // On first enrollment prove the complete download path with the installed
        // release. Never reinstall identical bytes just to test the updater.
        bool first = !File.Exists(WindowsFeed.Receipt);
        bool newer = release.IsNewer(baseline.Version, installer.FailedSha256) && release.Sha256 != installer.HeldBackSha256;
        if (first && !newer && (release.Version != baseline.Version || release.Sha256 != baseline.Sha256))
            throw new InvalidDataException("Waiting for the enrolled release.");
        try
        {
            // A known release can resume locally after support without another feed check.
            if (!first && newer && ReleaseInstaller.Busy())
            {
                await ReportAsync("deferred");
                do { await Task.Delay(TimeSpan.FromMinutes(1), ct); } while (ReleaseInstaller.Busy());
            }
            if (first || newer)
            {
                using var power = TryHoldPower(PowerRequestScope.HoldSystemAwakeForUpdate);
                if (!File.Exists(staged) || Package.Hash(staged) != release.Sha256)
                    await feed.StageAsync(release, staged, pin, ct);
                else Package.Verify(staged, release.Version, release.Sha256, pin);
                if (first)
                {
                    if (state == "failed" && !newer) throw new InvalidDataException("Bootstrap files no longer match.");
                    await ReportAsync("ready");
                    if (!newer) { File.Delete(staged); return; }
                }
                await feed.ReportAsync("installing", release.Version, release.Sha256, ct);
                ct.ThrowIfCancellationRequested();
                state = installer.Apply(staged, release.Version, release.Sha256);
                if (state == "installed") baseline = new(release.Version, release.Sha256, pin);
                if (state != "deferred") File.Delete(staged);
            }
            else if (release.Sha256 == installer.FailedSha256) state = recovered ? "recovered" : "failed";
            await ReportAsync(state);
        }
        catch (Exception) when (!ct.IsCancellationRequested)
        {
            try { await feed.ReportAsync("failed", release.Version, release.Sha256, ct); }
            catch (Exception reportError) { Trace.WriteLine(reportError.GetType().Name); }
            throw;
        }

        async Task ReportAsync(string outcome)
        {
            await feed.ReportAsync(outcome, baseline.Version, baseline.Sha256, ct);
            Durable.Write(WindowsFeed.Receipt, new { version = baseline.Version, sha256 = baseline.Sha256, state = outcome,
                updaterVersion = typeof(UpdateService).Assembly.GetName().Version!.ToString(3), at = DateTimeOffset.UtcNow });
            File.Delete(Path.Combine(Paths.Install, "error.json"));
        }
    }
}
