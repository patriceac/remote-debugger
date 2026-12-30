using System.Diagnostics;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger.Updater;

// A separate outbound poll, independent of the desktop, the support service,
// the normal release timer and any error in its update journal.
internal sealed class MaintenancePoller
{
    private sealed record Receipt(string Id, string Actor, string Operation, string Version, string Sha256,
        string State, string Detail, DateTimeOffset At);
    private static string Audit => Path.Combine(Paths.Data, "maintenance.json");
    private (string Target, string Account, DateTimeOffset At)? advertised;
    private static readonly TimeSpan Interval = TimeSpan.FromSeconds(60);
    private static readonly TimeSpan Active = TimeSpan.FromSeconds(10);

    internal async Task RunAsync(CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            TimeSpan delay = Interval;
            try
            {
                PrivilegedPathSafety.RequireUnderNonReparseRoot(Paths.Data, Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
                if (File.Exists(WindowsFeed.Enrolled) && File.Exists(Path.Combine(Paths.Data, "feed.pfx")) &&
                    !File.Exists(Path.Combine(Paths.Install, "removing")))
                {
                    using var identity = new X509Certificate2(Path.Combine(Paths.Data, "feed.pfx"), (string?)null,
                        X509KeyStorageFlags.EphemeralKeySet);
                    string target = identity.GetCertHashString(HashAlgorithmName.SHA256);
                    if (File.Exists(WindowsFeed.Enrolled) && target == File.ReadAllText(WindowsFeed.Enrolled))
                        delay = await PollAsync(new ReleaseFeed(identity), target, ct);
                }
            }
            catch (OperationCanceledException) when (ct.IsCancellationRequested) { break; }
            catch (Exception ex)
            {
                Trace.WriteLine("Maintenance poll: " + ex.GetType().Name);
                try { Durable.Write(Path.Combine(Paths.Install, "maintenance-error.json"), new
                    { at = DateTimeOffset.UtcNow, error = ex.GetType().Name, code = (ex as HttpRequestException)?.StatusCode }); }
                catch (Exception io) { Trace.WriteLine(io.GetType().Name); }
            }
            await Task.Delay(delay, ct).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        }
    }

    internal async Task<TimeSpan> PollAsync(ReleaseFeed feed, string target, CancellationToken ct)
    {
        string account = "", name = "";
        try
        {
            if (SoftwareMailbox.Read<SoftwarePresence>(SoftwareMailbox.Presence) is { } p &&
                p.Seen > DateTimeOffset.UtcNow.AddMinutes(-4) && MaintenanceOrder.Hash(p.Account))
                (account, name) = (p.Account, p.AccountName);
            if (advertised is not { } last || last.Target != target || last.Account != account ||
                last.At < DateTimeOffset.UtcNow.AddMinutes(-3))
            {
                await feed.SendAsync("jobs/presence", ct, JsonSerializer.SerializeToUtf8Bytes(new { account, accountName = name }));
                advertised = (target, account, DateTimeOffset.UtcNow);
            }
        }
        catch (Exception ex) when (!ct.IsCancellationRequested)
        {
            // Damage to a software mailbox must never block maintenance of Remote Debugger itself.
            Trace.WriteLine(ex.GetType().Name);
            account = "";
        }

        byte[] response = await feed.SendAsync("jobs/poll", ct);
        if (response.Length > 8192) throw new InvalidDataException("Oversized maintenance reply.");
        using var document = JsonDocument.Parse(response);
        var jobs = document.RootElement.GetProperty("jobs");
        if (jobs.GetArrayLength() > 2) throw new InvalidDataException("Invalid maintenance reply.");
        File.Delete(Path.Combine(Paths.Install, "maintenance-error.json"));
        var delay = Interval;
        foreach (var item in jobs.EnumerateArray().OrderBy(x => x.GetProperty("operation").GetString() == "install"))
        {
            var order = item.Deserialize<MaintenanceOrder>(Durable.Json) ?? throw new InvalidDataException();
            order.Verify(target, DateTimeOffset.UtcNow);
            if (order.IsSoftware)
            {
                if (order.Account == account)
                    delay = await SoftwareAsync(feed, order, item.GetProperty("state").GetString(), ct);
            }
            else await RecoveryAsync(feed, order, ct);
        }
        return delay;
    }

    private static Task Report(ReleaseFeed feed, MaintenanceOrder order, string state, string detail, CancellationToken ct) =>
        feed.SendAsync("jobs/report", ct, JsonSerializer.SerializeToUtf8Bytes(new { id = order.Id, state, detail }));

    private static async Task RecoveryAsync(ReleaseFeed feed, MaintenanceOrder order, CancellationToken ct)
    {
        // Persist the claim before mutation. Losing an acknowledgement, or replay
        // of a valid request, cannot repeat a repair or roll back a second time.
        var history = File.Exists(Audit)
            ? JsonSerializer.Deserialize<List<Receipt>>(File.ReadAllBytes(Audit), Durable.Json) ?? throw new InvalidDataException()
            : [];
        history.RemoveAll(x => x.At < DateTimeOffset.UtcNow.AddDays(-14));
        var previous = history.Find(x => x.Id == order.Id);
        if (previous != null)
        {
            await Report(feed, order, previous.State, previous.Detail, ct);
            return;
        }

        using var publisher = new X509Certificate2(X509Certificate.CreateFromSignedFile(Environment.ProcessPath!));
        string pin = publisher.GetCertHashString(HashAlgorithmName.SHA256);
        var installer = new ReleaseInstaller(pin);
        string staged = Path.Combine(Paths.Data, "repair.exe");
        string state, detail;
        try
        {
            if (order.Operation == "repair")
            {
                var release = await feed.CheckAsync(publisher, ct);
                if (release.Version != order.Version || release.Sha256 != order.Sha256)
                    throw new InvalidDataException("The selected release has been superseded.");
                await Report(feed, order, "downloading", "remote-debugger", ct);
                if (!File.Exists(staged) || Package.Hash(staged) != order.Sha256)
                    await feed.StageAsync(release, staged, pin, ct);
                else Package.Verify(staged, order.Version, order.Sha256, pin);
            }
            await Report(feed, order, "installing", order.Operation, ct);
            ct.ThrowIfCancellationRequested();
            order.Verify(File.ReadAllText(WindowsFeed.Enrolled), DateTimeOffset.UtcNow);
            Save("failed", "interrupted");
            using var power = UpdateService.TryHoldPower(PowerRequestScope.HoldSystemAwakeForUpdate);
            state = order.Operation == "repair" ? installer.Repair(staged, order.Version, order.Sha256)
                : installer.Rollback(order.Version, order.Sha256);
            detail = state == "deferred" ? "busy" : order.Operation;
        }
        catch (Exception ex) when (ex is not (OperationCanceledException or HttpRequestException))
        {
            state = "failed";
            detail = ex.GetType().Name;
        }
        if (state == "deferred")
        {
            history.RemoveAll(x => x.Id == order.Id);
            Durable.Write(Audit, history);
            await Report(feed, order, "waiting", detail, ct);
            return;
        }
        Save(state, detail);
        File.Delete(staged);
        if (state is "installed" or "rolledBack" && installer.LastInstalled is { } releaseInfo)
        {
            Durable.Write(WindowsFeed.Receipt, new { version = releaseInfo.Version, sha256 = releaseInfo.Sha256,
                state = "installed", updaterVersion = typeof(UpdateService).Assembly.GetName().Version!.ToString(3), at = DateTimeOffset.UtcNow });
            await feed.ReportAsync("installed", releaseInfo.Version, releaseInfo.Sha256, ct);
        }
        await Report(feed, order, state, detail, ct);

        void Save(string outcome, string reason)
        {
            history.RemoveAll(x => x.Id == order.Id);
            history.Add(new(order.Id, order.Actor, order.Operation, order.Version, order.Sha256, outcome, reason, DateTimeOffset.UtcNow));
            Durable.Write(Audit, history);
        }
    }

    private static async Task<TimeSpan> SoftwareAsync(ReleaseFeed feed, MaintenanceOrder order, string? state, CancellationToken ct)
    {
        var request = SoftwareMailbox.Read<SoftwareTicket>(SoftwareMailbox.Request);
        var result = SoftwareMailbox.Read<SoftwareResult>(SoftwareMailbox.Result);
        var now = DateTimeOffset.UtcNow;
        bool inspect = state == "pendingActivation";
        string phase = inspect ? "inspect" : "prepare";
        if (request?.Order.Id == order.Id && request.Until > now && result?.Answers(request) != true)
            return Active; // A current, already-authorized dispatch is in progress.
        if (result?.Id == order.Id)
        {
            string detail = result.Exit.ToString();
            switch (result.Exit)
            {
                case SoftwareExit.Installed:
                    await Report(feed, order, "installed", "confirmed", ct);
                    return Interval;
                case SoftwareExit.PendingActivation:
                case SoftwareExit.LauncherPending:
                    if (!inspect) await Report(feed, order, "pendingActivation", detail, ct);
                    double age = (now - DateTimeOffset.FromUnixTimeSeconds(order.Issued)).TotalMinutes;
                    if (result.At > now.AddMinutes(age < 15 ? -2 : age < 60 ? -10 : -30)) return Interval;
                    phase = "inspect";
                    break;
                case SoftwareExit.Prepared:
                    if (!inspect) phase = "install";
                    break;
                case SoftwareExit.InUse:
                    if (result.At > now.AddMinutes(-2))
                    {
                        if (state != "waiting") await Report(feed, order, "waiting", "InUse", ct);
                        return Interval;
                    }
                    phase = "install";
                    break;
                case SoftwareExit.Retry:
                case SoftwareExit.NoUser:
                    if (result.At > now.AddSeconds(-45))
                    {
                        if (!inspect) await Report(feed, order, "waiting", detail, ct);
                        return Interval;
                    }
                    break;
                default:
                    await Report(feed, order, "failed", detail, ct);
                    return Interval;
            }
        }
        // Obtain the relay's live authorization before creating the short-lived
        // dispatch. No app installer, URL, command or credential is sent to SYSTEM.
        await Report(feed, order, phase switch { "inspect" => "pendingActivation", "install" => "installing",
            _ => "downloading" }, phase, ct);
        order.Verify(File.ReadAllText(WindowsFeed.Enrolled), DateTimeOffset.UtcNow);
        Durable.Write(SoftwareMailbox.Request, new SoftwareTicket(order, phase, DateTimeOffset.UtcNow + SoftwareMailbox.Lease));
        return Active;
    }
}
