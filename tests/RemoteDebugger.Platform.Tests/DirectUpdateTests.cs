using System.Text.Json;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class DirectUpdateTests
{
    [Fact]
    public void MissingServiceVersionRequiresAnUpdaterConfirmationForThisDeviceAndRelease()
    {
        string id = Safety.Hash("PC");
        var release = new ExecutableSnapshot("agent.exe", 128, Safety.Hash("app"), "0.9.46.0", Safety.Hash("publisher"));
        bool Confirmed(string state, string? device = null, string? hash = null, string version = "0.9.46") =>
            MainForm.UpdaterConfirmsInstallation(Json.Element(new[] { new { fingerprint = device ?? id, state, version, sha256 = hash ?? release.Sha256 } }), id, release);
        Assert.True(Confirmed("installed"));
        Assert.True(Confirmed("ready"));
        Assert.False(Confirmed("installing"));
        Assert.False(Confirmed("failed"));
        Assert.False(Confirmed("ready", device: Safety.Hash("other")));
        Assert.False(Confirmed("ready", hash: Safety.Hash("other release")));
        Assert.False(Confirmed("installed", version: "0.9.45"));
    }

    [Fact]
    public void UpdateAllIncludesEnrolledPcsAndWaitsForVerifiedInstallation()
    {
        var pc = new MainForm.FleetDevice(new Peer("PC", "192.0.2.1", 45832, new string('a', 64)),
            "0.9.39", new string('b', 64), true, "available") { IndependentUpdater = true };
        Assert.True(pc.CanUpdateManually);
        Assert.False(pc.CanUseDirectUpdates);
        Assert.False((pc with { Online = false }).CanUpdateManually);
        Assert.False((pc with { State = "busy" }).CanUpdateManually);
        Assert.False((pc with { State = "scheduled" }).CanUpdateManually);
        var release = new ExecutableSnapshot("agent.exe", 128, new string('c', 64), "0.9.40.0", new string('d', 64));
        MainForm.FleetDevice Report(string state, string? hash = null) => MainForm.ApplyUpdaterReport(pc, release,
            Json.Element(new { state, version = "0.9.40", sha256 = hash ?? release.Sha256 }));
        Assert.Equal(pc.Version, Report("installing").Version);
        Assert.Equal(pc.Sha256, Report("failed").Sha256);
        Assert.Equal("busy", Report("deferred").State);
        Assert.Equal("conflict", Report("ready", pc.Sha256).State);
        Assert.Equal("current", Report("installed").State);
        Assert.Equal(release.Sha256, Report("installed").VerifiedUpdateSha256);
    }

    private sealed class FeedClock : TimeProvider
    {
        public long Minutes;
        public override long TimestampFrequency => 1;
        public override long GetTimestamp() => Minutes * 60;
    }

    [Fact]
    public async Task SlowFeedTracksOnlyConfirmedPartsAndWaitsForTheReceipt()
    {
        var clock = new FeedClock();
        var pc = new MainForm.FleetDevice(new Peer("PC", "192.0.2.1", 45832, Safety.Hash("PC")), "0.12.0") { IndependentUpdater = true };
        var release = new ExecutableSnapshot("agent.exe", 200L << 20, Safety.Hash("release"), "0.12.1.0", Safety.Hash("publisher"));
        JsonElement Part(string at, int n, string? hash = null) => Json.Element(new { reportedUtc = "01", state = "ready",
            progressUtc = at, downloadSha256 = hash ?? release.Sha256, downloadedBytes = n * Manifest.ChunkSize });
        JsonElement Receipt(string at, string state) => Json.Element(new { reportedUtc = at, state, version = "0.12.1", sha256 = release.Sha256 });
        var rows = new List<MainForm.FleetDevice>();
        var next = new Queue<JsonElement>([Part("02", 0), Part("03", 1), Part("03", 1), Part("04", 5, pc.Peer.Fingerprint),
            Part("05", 13), Part("06", 12), Receipt("07", "installing"), Receipt("08", "installed")]);
        await MainForm.FollowFeedAsync(pc, release, Receipt("01", "ready"), () =>
        {
            clock.Minutes += 5;
            if (clock.Minutes == 10) throw new System.Net.Http.HttpRequestException();
            return Task.FromResult(next.Dequeue());
        }, (row, update) =>
        {
            rows.Add(row);
            if (row.State == "transferring") Assert.Equal(row.Percent, update!.TransferPercent);
        }, default, clock);
        Assert.Equal(["checking", "transferring", "transferring", "transferring", "restarting", "current"], rows.Select(x => x.State));
        Assert.Equal([0, 0, 8, 96, 0, 100], rows.Select(x => x.Percent));
        Assert.Equal(pc.Version, rows[^2].Version);
        Assert.Equal(release.Sha256, rows[^1].VerifiedUpdateSha256);
    }

    [Fact]
    public async Task TransientDownloadErrorCanRetryButAnInstallFailureRemainsVisible()
    {
        var pc = new MainForm.FleetDevice(new Peer("PC", "192.0.2.1", 45832, Safety.Hash("PC")), "0.12.0");
        var release = new ExecutableSnapshot("agent.exe", 200L << 20, Safety.Hash("release"), "0.12.2.0", Safety.Hash("publisher"));
        JsonElement Report(int n, string state, int? bytes = null) => Json.Element(new { reportedUtc = n.ToString(), state,
            updaterVersion = "1.1.1", sha256 = release.Sha256, progressUtc = bytes.HasValue ? "3" : null,
            downloadSha256 = release.Sha256, downloadedBytes = bytes });
        var next = new Queue<JsonElement>([Report(2, "failed"), Report(2, "failed", Manifest.ChunkSize),
            Report(4, "installing"), Report(5, "failed")]);
        var rows = new List<MainForm.FleetDevice>();
        await MainForm.FollowFeedAsync(pc, release, Report(1, "ready"), () => Task.FromResult(next.Dequeue()),
            (row, _) => rows.Add(row), default);
        Assert.Equal(["checking", "checking", "transferring", "restarting", "failed"], rows.Select(x => x.State));
        Assert.Equal(UiText.Get("UpdateRetrying"), rows[1].Detail);
        Assert.Equal(8, rows[2].Percent);
        Assert.Equal(pc.Version, rows[^1].Version);
    }

    [Fact]
    public async Task SilentUpdaterLeavesConfirmationPendingInsteadOfClaimingFailure()
    {
        var clock = new FeedClock();
        var pc = new MainForm.FleetDevice(new Peer("PC", "192.0.2.1", 45832, Safety.Hash("PC")), "0.12.0", Online: true);
        var release = new ExecutableSnapshot("agent.exe", 128, Safety.Hash("release"), "0.12.1.0", Safety.Hash("publisher"));
        var old = Json.Element(new { reportedUtc = "01", state = "failed" });
        await MainForm.FollowFeedAsync(pc, release, old, () =>
        {
            clock.Minutes += 15;
            return Task.FromResult(old);
        }, (row, _) => pc = row, default, clock);
        Assert.Equal("pending", pc.State);
        Assert.True(pc.CanUpdateManually);
        Assert.Empty(pc.VerifiedUpdateSha256);
    }

    [Fact]
    public void PendingDevicesRetryEveryTwelveHoursAndCurrentFleetSleepsUntilNewWork()
    {
        var now = DateTimeOffset.UtcNow;
        var schedule = new DirectUpdateSchedule(now);
        schedule.Refresh(["pc:release1"], now);
        Assert.Equal(now.AddMinutes(10), schedule.DueUtc);
        schedule.Refresh(["pc:release1", "pc2:release1"], now.AddMinutes(4));
        Assert.Equal(now.AddMinutes(10), schedule.DueUtc);
        now = now.AddMinutes(10);
        schedule.Defer(now); // Offline, busy, or failed: leave it pending.
        schedule.Refresh(["pc:release1"], now.AddMinutes(1));
        Assert.Equal(now.AddHours(12), schedule.DueUtc);
        schedule.Refresh(["pc:release1"], now.AddMinutes(2), ["pc:release1"]);
        Assert.Equal(now.AddMinutes(2), schedule.DueUtc);
        schedule.Defer(now.AddMinutes(2));
        schedule.Refresh(["pc:release1"], now.AddMinutes(3), ["pc:release1"]);
        Assert.Equal(now.AddHours(12).AddMinutes(2), schedule.DueUtc);
        schedule.Refresh([], now.AddHours(12));
        Assert.Null(schedule.DueUtc);
        schedule.Refresh([], now.AddDays(1));
        Assert.Null(schedule.DueUtc);
        schedule.Refresh(["pc:release2"], now.AddDays(1));
        Assert.Equal(now.AddDays(1), schedule.DueUtc);
        schedule.Defer(now.AddDays(1));
        schedule.Refresh(["pc:release2", "new-pc:release2"], now.AddDays(1).AddSeconds(1));
        Assert.Equal(now.AddDays(1).AddSeconds(1), schedule.DueUtc);
    }

    [Fact]
    public void SavedDirectIdentityAndVerifiedReleaseSurviveRelayDiscoveryAndRestart()
    {
        string hash = new('b', 64);
        var lan = new Peer("PC", "192.0.2.1", 45832, new string('a', 64), "RD-0123-4567-89AB-CDEF");
        var relay = lan with { Host = lan.SupportId, Port = 443 };
        var device = new MainForm.FleetDevice(lan).Observe(relay) with { VerifiedUpdateSha256 = hash };
        var restored = JsonSerializer.Deserialize<MainForm.FleetDevice>(JsonSerializer.Serialize(device, Json.Options), Json.Options)!;
        Assert.Equal(lan.Host, restored.DirectPeer.Host);
        Assert.False(restored.NeedsDirectUpdate(hash, null));
        Assert.True(restored.NeedsDirectUpdate(new string('c', 64), null));
        Assert.False((restored with { IndependentUpdater = true }).NeedsDirectUpdate(new string('c', 64), null));
        var relayOnly = new MainForm.FleetDevice(relay);
        Assert.False(relayOnly.NeedsDirectUpdate(hash, null));
        Assert.True(relayOnly.NeedsDirectUpdate(hash, new("wan.example", 45832)));
        Assert.False((relayOnly with { Peer = relay with { Fingerprint = "" } }).NeedsDirectUpdate(hash, new("wan.example", 45832)));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task BackgroundUpdateDiscoversOnlyAfterSavedRouteFails(bool reachable)
    {
        var saved = new Peer("PC", "192.0.2.1", 45832, Safety.Hash("PC"));
        var moved = saved with { Host = "192.0.2.2" };
        var nearby = new Lazy<Task<List<Peer>>>(() => Task.FromResult(new List<Peer> { moved }));
        var calls = new List<Peer>();
        var result = await MainForm.InspectDirectUpdateAsync(new(saved), peer =>
        {
            calls.Add(peer);
            if (peer == saved && !reachable) throw new IOException();
            return Task.FromResult(Json.Element(new { }));
        }, nearby, default);
        Assert.Equal(!reachable, nearby.IsValueCreated);
        Assert.Equal(reachable ? new[] { saved } : new[] { saved, moved }, calls);
        Assert.Equal(reachable ? saved : moved, result.Device.DirectPeer);
    }

    [Fact]
    public async Task DirectOnlyFallsBackToConfiguredWanOnEveryNewConnection()
    {
        var routes = new List<Connection>();
        var connection = new Connection("RD-0123-4567-89AB-CDEF", 443, new string('a', 64), "token",
            "https://relay.example", "127.0.0.1", 45832, new("wan.example", 55001));
        var client = new RemoteClient(connection, (route, _) =>
        {
            routes.Add(route);
            return route.Host == "127.0.0.1" ? throw new IOException("LAN offline") : Task.FromResult<Stream>(new MemoryStream());
        }) { DirectOnly = true };
        using var initial = await client.OpenTransportAsync(default);
        using var reconnect = await client.OpenTransportAsync(default);
        Assert.Equal(new[] { "127.0.0.1", "wan.example", "127.0.0.1", "wan.example" }, routes.Select(route => route.Host));
        Assert.All(routes, route => { Assert.Empty(route.RelayUrl); Assert.Equal(connection.Fingerprint, route.Fingerprint); });
        Assert.Equal("Direct WAN", client.ActiveRoute);
    }

    [Theory]
    [InlineData("inspect")]
    [InlineData("begin")]
    [InlineData("transfer")]
    [InlineData("resume")]
    [InlineData("health")]
    [InlineData("release")]
    public async Task AutomaticUpdateNeverUsesRelayWhenDirectRoutesFail(string operation)
    {
        var routes = new List<Connection>();
        var client = new RemoteClient(new("RD-0123-4567-89AB-CDEF", 443, new string('a', 64), "token",
            "https://relay.example", "127.0.0.1", 45832, new("wan.example", 55001)), (route, _) =>
        {
            routes.Add(route);
            throw new IOException("Direct endpoint offline");
        }) { DirectOnly = true };
        using var input = new MemoryStream([1]);
        await Assert.ThrowsAnyAsync<IOException>(async () =>
        {
            switch (operation)
            {
                case "inspect": await client.AdminRequestAsync("admin.inspect", default); break;
                case "begin": await client.SendUpdateAsync("update.begin"); break;
                case "transfer": await client.TransferUpdateAsync("transaction", input, 1, null, default); break;
                case "release": await client.ReleaseUpdateAsync(default); break;
                default: await client.CallAsync("update." + operation); break;
            }
        });
        Assert.NotEmpty(routes);
        Assert.Contains(routes, route => route.Host == "wan.example");
        Assert.All(routes, route =>
        {
            Assert.Contains(route.Host, new[] { "127.0.0.1", "wan.example" });
            Assert.Empty(route.RelayUrl);
        });
    }
}
