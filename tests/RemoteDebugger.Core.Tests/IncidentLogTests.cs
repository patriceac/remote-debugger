using RemoteDebugger.Core;
using Xunit;

public sealed class IncidentLogTests : IDisposable
{
    private readonly string root = Path.Combine(Path.GetTempPath(), "rd-diagnostics-" + Guid.NewGuid().ToString("N"));
    private sealed class Clock : TimeProvider
    {
        public DateTimeOffset Now = new(2026, 9, 21, 12, 0, 0, TimeSpan.Zero);
        public override DateTimeOffset GetUtcNow() => Now;
    }
    private static readonly SupportDiagnosticContext Context = new("test-pc", "controller", "1.0", "session-1");

    [Fact]
    public void RepeatedFaultsShareOneReportAndExceptionMessagesCannotLeakClipboardOrPasswords()
    {
        var clock = new Clock(); var log = new IncidentLog(root, clock);
        log.Record("heartbeat", Context);
        log.Record("input_failed", Context, "input_blocked", new Exception("secret clipboard password"), true);
        clock.Now = clock.Now.AddSeconds(10);
        log.Record("input_failed", Context, "input_blocked", new Exception("secret clipboard password"), true);
        var report = Assert.Single(log.Read());
        Assert.Equal(2, report.Occurrences);
        Assert.Contains(report.History, entry => entry.Name == "heartbeat");
        Assert.All(Directory.GetFiles(log.DirectoryPath), path => Assert.DoesNotContain("secret clipboard password", File.ReadAllText(path)));
        File.WriteAllText(Path.Combine(log.DirectoryPath, $"{clock.Now:yyyyMMdd}-incident-{Guid.NewGuid():N}.json"), "interrupted JSON");
        Assert.Single(log.Read());
    }

    [Fact]
    public void RetentionRemovesOnlyOwnedOldReportsAndPlannedRestartsAreNotIncidents()
    {
        var clock = new Clock(); var log = new IncidentLog(root, clock);
        log.Record("update_failed", Context, incident: true);
        File.WriteAllText(Path.Combine(log.DirectoryPath, "keep-user-file.txt"), "keep");
        clock.Now = clock.Now.AddDays(30);
        Assert.Empty(log.Read());
        Assert.True(File.Exists(Path.Combine(log.DirectoryPath, "keep-user-file.txt")));
        log.BeginRun(Context); log.PlannedExit(Context);
        new IncidentLog(root, clock).BeginRun(Context);
        Assert.Empty(log.Read());
        log.PlannedExit(Context);
        log.CancelPlannedExit(Context);
        new IncidentLog(root, clock).BeginRun(Context);
        Assert.Equal("previous_process_ended_unexpectedly", Assert.Single(log.Read()).Failure.Name);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void DeferredCleanupRemovesExpiredFilesOnFirstUse(bool read)
    {
        var clock = new Clock();
        var original = new IncidentLog(root, clock);
        original.Record("old", Context);
        string expired = Assert.Single(Directory.GetFiles(original.DirectoryPath));
        clock.Now += IncidentLog.Retention;
        var helper = new IncidentLog(root, clock, deferPrune: true);
        Assert.True(File.Exists(expired));
        if (read) Assert.Empty(helper.Read());
        else helper.Record("new", Context);
        Assert.False(File.Exists(expired));
    }

    [Fact]
    public void RecentConnectionReportsKeepPeerAndRouteDistinctBeforeLimiting()
    {
        var clock = new Clock();
        var log = new IncidentLog(root, clock);
        var peer = Context with { PeerFingerprint = "test-peer" };
        log.Record("route_failed", peer with { Route = "Direct LAN" }, "timeout", incident: true);
        clock.Now = clock.Now.AddSeconds(10);
        log.Record("route_failed", peer with { Route = "Direct WAN" }, "timeout", incident: true);
        clock.Now = clock.Now.AddSeconds(10);
        log.Record("route_failed", peer with { PeerFingerprint = "another-peer", Route = "Direct LAN" }, "timeout", incident: true);

        var reports = log.ReadMatching(failure => failure.Context.PeerFingerprint == peer.PeerFingerprint, 2);
        Assert.Equal(new[] { "Direct WAN", "Direct LAN" }, reports.Select(report => report.Failure.Context.Route));
        Assert.All(reports, report => Assert.Equal(1, report.Occurrences));
    }

    public void Dispose() { if (Directory.Exists(root)) Directory.Delete(root, true); }
}
