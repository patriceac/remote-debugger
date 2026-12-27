using RemoteDebugger;
using RemoteDebugger.Core;
using System.Text.Json;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class TransactionalUpdateTests
{
    private static readonly ExecutableSnapshot Release = new(Path.GetFullPath("RemoteDebugger.exe"), 103,
        new string('A', 64), "0.9.11.0", new string('B', 64));

    [Fact]
    public void SetupRetiresOnlyProvenObsoleteHealthWaitsBeforeTheFirstSwap()
    {
        string dir = Directory.CreateTempSubdirectory("rd-setup-").FullName;
        try
        {
            string app = Path.Combine(dir, "RemoteDebugger.exe");
            File.WriteAllText(app, "installed");
            var now = DateTimeOffset.UtcNow;
            var installed = Release with { Path = app, Size = new FileInfo(app).Length, FileVersion = "0.9.8.0",
                Sha256 = Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(File.ReadAllBytes(app))) };
            string Write(int state, ExecutableSnapshot candidate, int days)
            {
                string transactionId = candidate.Sha256[..32].ToLowerInvariant();
                string path = Path.Combine(dir, transactionId + ".json");
                File.WriteAllText(path, Json.Text(new { transactionId, state, candidate, updatedUtc = now.AddDays(-days),
                    reconnectExpiresUtc = now.AddDays(-days).AddMinutes(5) }));
                return path;
            }
            string old = Write(5, Release with { FileVersion = "0.9.6.0" }, 2);
            Assert.Throws<InvalidOperationException>(() => SupportInstaller.CheckUpdateHistory(dir, app, true));
            Write(6, installed, 1);
            Assert.Throws<InvalidOperationException>(() => SupportInstaller.CheckUpdateHistory(dir, app, false));
            SupportInstaller.CheckUpdateHistory(dir, app, true);
            Assert.True(File.Exists(old + ".superseded"));
            File.WriteAllText(app, "0.10.1");
            SupportInstaller.CheckUpdateHistory(dir, app, false);
        }
        finally { Directory.Delete(dir, true); }
    }

    [Fact]
    public void FirstUpgradeRequiresARestorableDesktop()
    {
        var old = Release with { FileVersion = "0.9.10.0", Sha256 = new('D', 64) };
        var snapshot = Json.Element(new { serviceVersion = "0.9.10" });
        AgentUpdateClient.RequireSafeTransition(Release, old, snapshot);
        Assert.Throws<InvalidOperationException>(() => AgentUpdateClient.RequireSafeTransition(Release, old,
            Json.Element(new { serviceVersion = "0.9.10", independentUpdater = true })));
        Assert.Throws<InvalidOperationException>(() => AgentUpdateClient.RequireSafeTransition(Release,
            old with { FileVersion = "0.6.38" }, Json.Element(new { serviceVersion = "0.6.38" })));
        Assert.Throws<InvalidOperationException>(() => AgentUpdateClient.RequireSafeTransition(Release, old,
            Json.Element(new { serviceVersion = "0.9.9" })));
        Assert.Throws<InvalidOperationException>(() => AgentUpdateClient.RequireSafeTransition(Release, old,
            Json.Element(new { serviceVersion = "0.9.10", signedOut = true })));
        JsonElement Heartbeat(bool inputReady) => Json.Element(new { agentBinarySha256 = old.Sha256, maintenance = new { inputReady } });
        Assert.False(AgentUpdateClient.DesktopReady(Heartbeat(false), old));
        Assert.False(AgentUpdateClient.DesktopReady(Heartbeat(true), Release));
        Assert.True(AgentUpdateClient.DesktopReady(Heartbeat(true), old));
        var rollback = Json.Element(new { transaction = new { state = "RolledBack", candidate = Release } });
        Assert.True(AgentUpdateClient.AlreadyRolledBack(rollback, Release));
        Assert.False(AgentUpdateClient.AlreadyRolledBack(rollback, old));
    }

    [Fact]
    public async Task ProbeDoesNotCommitAndLostBrokerReplyUsesTheJournal()
    {
        using var root = new TemporaryDirectory();
        string id = Guid.NewGuid().ToString("N");
        var calls = new List<string>();
        bool committed = false;
        using var agent = new AgentUpdateService(root.Path, (_, _) => throw new InvalidOperationException(), null,
            _ => Task.FromResult(Release), (operation, _, _) =>
            {
                calls.Add(operation);
                if (operation == "update.remoteHealthy") { committed = true; throw new IOException("lost reply"); }
                return Task.FromResult(Json.Element(new { transactionId = id, state = committed ? "Completed" : "RunningPendingRemoteHealth" }));
            }, ["--update-transaction", id]);
        Task<Reply> Send(string operation) => agent.DispatchAsync(new Request(Guid.NewGuid().ToString(), "", operation,
            Json.Element(new { transactionId = id, ticket = "fixture", sha256 = Release.Sha256 })), default);
        Assert.False((await Send("update.confirm")).Ok);
        Assert.True((await Send("update.health")).Ok);
        Assert.False(committed);
        Assert.False(agent.ControllerSynchronized);
        Assert.True((await Send("update.confirm")).Ok);
        Assert.True(agent.ControllerSynchronized);
        Assert.Equal(["update.status", "update.probe", "update.remoteHealthy", "update.status"], calls);
    }

    [Fact]
    public void LostControllerAckRequiresMatchingServiceAndDurableDecision()
    {
        string id = Guid.NewGuid().ToString("N");
        JsonElement Evidence(string transactionId, string state, string service) =>
            Json.Element(new { agent = Release, platform = new { available = true }, serviceVersion = service,
                transaction = new { transactionId, state, active = false } });
        AgentUpdateClient.RequireCommittedSnapshot(Release, id, Evidence(id, "Completed", "0.9.11"));
        foreach (var other in new[] { Evidence(id, "RolledBack", "0.9.11"), Evidence(id, "Completed", "0.9.10"),
                     Evidence("wrong", "Completed", "0.9.11") })
            Assert.Throws<InvalidOperationException>(() => AgentUpdateClient.RequireCommittedSnapshot(Release, id, other));
    }

    [Fact]
    public void RecoveryRestartsFromTheLastDurableRecord()
    {
        using var root = new TemporaryDirectory();
        var path = Path.Combine(root.Path, "pending.json");
        var now = DateTimeOffset.UtcNow;
        var pending = new GuardedRelease("fixture", "remote", 42, 100, now.AddMinutes(1), "", "", "", "", true);
        UpdateTrial.Write(path, pending);
        File.WriteAllText(path + ".new", "{");
        var afterCrash = JsonSerializer.Deserialize<GuardedRelease>(File.ReadAllText(path), Json.Options)!;
        Assert.False(afterCrash.RollBack(true, now));
        Assert.True(afterCrash.RollBack(false, now));
        Assert.True(afterCrash.RollBack(true, pending.Deadline));
        Assert.True((afterCrash with { TransactionId = null }).RollBack(true, pending.Deadline));
        UpdateTrial.Write(path, pending with { Abort = true });
        Assert.True(JsonSerializer.Deserialize<GuardedRelease>(File.ReadAllText(path), Json.Options)!.RollBack(true, now));
    }

    private sealed class TemporaryDirectory : IDisposable
    {
        public string Path { get; } = Directory.CreateTempSubdirectory("rd-upgrade-").FullName;
        public void Dispose() => Directory.Delete(Path, true);
    }
}
