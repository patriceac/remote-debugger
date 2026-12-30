using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

public sealed class RestartResumeStoreTests
{
    private sealed class Clock : TimeProvider
    {
        public DateTimeOffset Now = DateTimeOffset.UtcNow;
        public override DateTimeOffset GetUtcNow() => Now;
    }

    [Fact]
    public void LockChangesOnlyAffectTheRestartDuringItsOriginalSessionAndCountdown()
    {
        var before = DateTimeOffset.UtcNow;
        var restart = new RestartAuthorization(new('a', 64), new('b', 64), new('c', 64), new('d', 64), "boot", before.AddHours(1));
        var pending = new PowerJournal(Guid.NewGuid().ToString("N"), "user", "boot", "restart", before.AddHours(1), before.AddSeconds(10),
            false, 2, [], Issued: true, Restart: restart);
        Assert.True(PrivilegedPowerManager.TracksRestartSession(pending, 1, 1, before.AddSeconds(8)));
        Assert.False(PrivilegedPowerManager.TracksRestartSession(pending, 1, 2, before.AddSeconds(8)));
        Assert.False(PrivilegedPowerManager.TracksRestartSession(pending, 1, 1, pending.CountdownEndUtc));
        Assert.False(PrivilegedPowerManager.TracksRestartSession(pending with { Issued = false }, 1, 1, before.AddSeconds(8)));
        Assert.False(restart.RestoreUnlocked);
    }
    [Fact]
    public void SignedOutCancellationRequiresTheSamePendingRestartAndRegisteredAccountAfterBoot()
    {
        var now = DateTimeOffset.UtcNow;
        string id = Guid.NewGuid().ToString("N");
        var pending = new PowerJournal(id, "user", "first", "restart", now.AddHours(1), now, false, 3, [], Issued: true);
        bool CanCancel(PowerJournal candidate) => PrivilegedPowerManager.CanAbandonRestart(candidate, id, "user", "second", now);
        Assert.True(CanCancel(pending));
        Assert.False(CanCancel(pending with { Id = Guid.NewGuid().ToString("N") }));
        Assert.False(CanCancel(pending with { UserSid = "other" }));
        Assert.False(CanCancel(pending with { BootId = "second" }));
        Assert.False(CanCancel(pending with { ExpiresUtc = now }));
        Assert.False(CanCancel(pending with { OneTimeLogin = true }));
    }

    [Fact]
    public void CancellationRevokesOnlyTheSignInSessionUsedForThatRestart()
    {
        var login = new DesktopHandoff(new('a', 64), new('b', 64), new('c', 64), new('d', 64), DateTimeOffset.UtcNow.AddMinutes(10), false);
        var cancelled = new CancelledRestart(Guid.NewGuid().ToString("N"), login.GrantHash);
        Assert.True(cancelled.Revokes(login));
        Assert.False(cancelled.Revokes(login with { GrantHash = new('e', 64) }));
    }

    [Fact]
    public void EarlyLoginKeepsOnlyTheSamePendingRestartAcrossTheBoot()
    {
        var now = DateTimeOffset.UtcNow;
        string id = Guid.NewGuid().ToString("N"), device = new('A', 64);
        var desktop = new RestartAuthorization(new('B', 64), new('C', 64), new('D', 64), new('E', 64),
            "first", now.AddMinutes(10), id, ControllerFingerprint: new('F', 64));
        var worker = desktop with { RestoreUnlocked = true };
        Assert.Equal(worker, PrivilegedPowerManager.ForReturnedSession((7, worker), 7, now));
        Assert.Null(PrivilegedPowerManager.ForReturnedSession((7, worker), 8, now));
        Assert.Null(PrivilegedPowerManager.ForReturnedSession((7, worker), 7, worker.ExpiresUtc));
        string binding = worker.PendingBinding(device);
        Assert.True(desktop.MatchesPending(binding, device, "second", now));
        Assert.False(desktop.MatchesPending(binding, device, "first", now));
        Assert.False(desktop.MatchesPending(binding, device, "second", desktop.ExpiresUtc));
        Assert.False(desktop.MatchesPending(binding, new('1', 64), "second", now));
        Assert.False((desktop with { TicketHash = new('2', 64) }).MatchesPending(binding, device, "second", now));
        Assert.False((desktop with { ControllerFingerprint = new('3', 64) }).MatchesPending(binding, device, "second", now));
        Assert.False(worker.Pending(now, new CancelledRestart(id, worker.GrantHash)));
    }

    [Fact]
    public void AProtectedUpdateCanResumeOnlyWithItsApprovedControllerIdentity()
    {
        string root = Path.Combine(Path.GetTempPath(), "RemoteDebuggerUpdate-" + Guid.NewGuid().ToString("N"));
        try
        {
            var store = new SessionResumeStore(root);
            string binary = ExecutableIdentity.Sha256, controller = new('F', 64);
            var legacy = store.Create(new('a', 64), binary, binary, binary, DateTimeOffset.UtcNow.AddMinutes(2));
            var old = Assert.IsType<ResumableSession>(store.Restore(legacy.Ticket));
            Assert.False(AgentServer.CanRestoreController(true, old.ControllerFingerprint));
            Assert.True(AgentServer.CanRestoreController(false, old.ControllerFingerprint));
            var issued = store.Create(new('a', 64), binary, binary, binary, DateTimeOffset.UtcNow.AddMinutes(2), controllerFingerprint: controller);
            var saved = Assert.IsType<ResumableSession>(store.Restore(issued.Ticket));
            Assert.Equal(controller, saved.ControllerFingerprint);
            Assert.True(AgentServer.CanRestoreController(true, saved.ControllerFingerprint));
            Assert.False(AgentServer.CanRestoreController(false, saved.ControllerFingerprint));
            Assert.False(AgentServer.CanRestoreController(true, "invalid"));
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }

    [Fact]
    public void RestartGrantRequiresNewBootSameBinaryAndUnexpiredTicket()
    {
        string root = Path.Combine(Path.GetTempPath(), "RemoteDebuggerRestartTests-" + Guid.NewGuid().ToString("N"));
        try
        {
            var time = new Clock(); string boot = "first"; string binary = new('c', 64);
            bool bootReadable = true;
            var store = new RestartResumeStore(root, () => bootReadable ? boot : throw new IOException("Boot provider unavailable."), time);
            string operationId = Guid.NewGuid().ToString("N");
            string controller = new('D', 64);
            string CurrentBinary() => binary;
            Assert.Null(store.Restore(() => throw new InvalidOperationException("Unexpected binary read without a ticket.")));
            var issued = store.Create(new('a', 64), new('b', 64), binary, operationId, controller);
            Assert.Null(store.Restore(CurrentBinary));
            boot = "second";
            var restored = Assert.IsType<RestartAuthorization>(store.Restore(CurrentBinary));
            Assert.Equal(controller, restored.ControllerFingerprint);
            Assert.Equal(restored, store.Restore(CurrentBinary, Guid.NewGuid().ToString("N")));
            Assert.Equal(Safety.Hash(issued.Ticket), restored.TicketHash);
            Assert.Equal(time.Now.AddHours(1), restored.ExpiresUtc);
            bootReadable = false; Assert.Null(store.Restore(CurrentBinary)); bootReadable = true;
            Assert.Null(store.Restore(() => new('d', 64)));
            time.Now = time.Now.AddHours(1); Assert.Null(store.Restore(CurrentBinary));
            time.Now = time.Now.AddHours(-1);
            Assert.Null(store.Restore(CurrentBinary, operationId));
            Assert.Null(store.Restore(CurrentBinary));
            Assert.False(File.Exists(Path.Combine(root, "restart-session.resume")));
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }
}
