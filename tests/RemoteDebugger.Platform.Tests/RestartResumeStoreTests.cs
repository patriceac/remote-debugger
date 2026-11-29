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
    public void RestartGrantRequiresNewBootSameBinaryAndUnexpiredTicket()
    {
        string root = Path.Combine(Path.GetTempPath(), "RemoteDebuggerRestartTests-" + Guid.NewGuid().ToString("N"));
        try
        {
            var time = new Clock(); string boot = "first"; string binary = new('c', 64);
            bool bootReadable = true;
            var store = new RestartResumeStore(root, () => bootReadable ? boot : throw new IOException("Boot provider unavailable."), time);
            string operationId = Guid.NewGuid().ToString("N");
            var issued = store.Create(new('a', 64), new('b', 64), binary, operationId);
            Assert.Null(store.Restore(binary));
            boot = "second";
            var restored = Assert.IsType<RestartAuthorization>(store.Restore(binary));
            Assert.Equal(restored, store.Restore(binary, Guid.NewGuid().ToString("N")));
            Assert.Equal(Safety.Hash(issued.Ticket), restored.TicketHash);
            Assert.Equal(time.Now.AddHours(1), restored.ExpiresUtc);
            bootReadable = false; Assert.Null(store.Restore(binary)); bootReadable = true;
            Assert.Null(store.Restore(new('d', 64)));
            time.Now = time.Now.AddHours(1); Assert.Null(store.Restore(binary));
            time.Now = time.Now.AddHours(-1);
            Assert.Null(store.Restore(binary, operationId));
            Assert.Null(store.Restore(binary));
            Assert.False(File.Exists(Path.Combine(root, "restart-session.resume")));
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }
}
