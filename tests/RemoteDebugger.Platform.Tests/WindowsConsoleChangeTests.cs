using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class WindowsConsoleChangeTests
{
    [Fact]
    public void DesktopChangesResetOnceAndResumeOnlyWhenReady()
    {
        var client = new RemoteClient(new Connection("desktop", 1, "", ""));
        (bool, bool) Observe(long generation, bool ready, bool signedOut = false) => client.ObserveDesktopHeartbeat(
            Json.Element(new { desktopGeneration = generation, desktopReady = ready, signedOut, screenShareOnly = signedOut }));
        Assert.Equal((false, false), Observe(1, true));
        Assert.Equal((true, false), Observe(2, false));
        Assert.False(client.DesktopReady);
        Assert.Equal((false, false), Observe(2, false));
        Assert.Equal((false, true), Observe(2, true, true));
        Assert.True(client.SignInDesktopInput && client.ScreenShareOnly);
        Assert.Equal((false, false), Observe(2, true, true));
        Assert.Equal((true, true), Observe(3, true));
        Assert.False(client.SignInDesktopInput || client.ScreenShareOnly);
        Assert.Equal((true, false), Observe(3, false));
        Assert.Equal((false, false), Observe(3, false));
        Assert.Equal((false, true), Observe(3, true));
    }

    [Fact]
    public async Task DesktopClosingBeforeWindowsReportsLogoffOnlyRetriesStatus()
    {
        string id = new('D', 64);
        var old = new WindowsConsolePosition(4, 8000, 100000, false);
        var logoff = new WindowsConsoleChange(4, 14000, true, Guid.NewGuid().ToString("N"));
        int checks = 0;
        var result = await old.WaitForChangeAsync(id, _ => ++checks == 1
            ? throw new IOException("Previous receiver closed")
            : Task.FromResult(Json.Element(new { fingerprint = id, receiverMode = "signedOut", busy = false, updating = false,
                console = new WindowsConsolePosition(5, 16000, 100000, true), consoleChange = logoff })), default);
        Assert.Equal(2, checks);
        Assert.Equal(logoff.Id, result);
    }

    [Fact]
    public void ReconnectRequiresTheSameDeviceAndBootAndAnIdleMatchingReceiver()
    {
        var old = new WindowsConsolePosition(3, 4000, 100000, false);
        var change = new WindowsConsoleChange(3, 5000, true, Guid.NewGuid().ToString("N"));
        string id = new('D', 64);
        string? Check(bool busy = false, string mode = "signedOut", long boot = 100000, string? other = null) =>
            old.NextChange(id, Json.Element(new { fingerprint = other ?? id, receiverMode = mode, busy, updating = false,
                console = new WindowsConsolePosition(4, 6000, boot, true), consoleChange = change }));
        Assert.Equal(change.Id, Check());
        Assert.Null(Check(busy: true));
        Assert.Null(Check(mode: "lockScreen"));
        Assert.Null(Check(boot: 105000));
        Assert.Null(Check(other: new string('B', 64)));
    }

    [Fact]
    public void OnlyAFreshOppositeTransitionAfterTheSameSessionsHeartbeatMatches()
    {
        var logoff = new WindowsConsoleChange(3, 5_000, true, Guid.NewGuid().ToString("N"));
        Assert.True(logoff.Matches(3, 4_000, false, 6_000));
        Assert.True(logoff.AppliesTo(ReceiverMode.SignedOut, 4, 6_000));
        Assert.False(logoff.AppliesTo(ReceiverMode.LockScreen, 3, 6_000));
        Assert.False(logoff.Matches(4, 4_000, false, 6_000));
        Assert.False(logoff.Matches(3, 4_000, true, 6_000));
        Assert.False(logoff.Matches(3, 5_000, false, 6_000));
        Assert.False(logoff.Matches(3, 4_000, false, 4_999));
        Assert.False(logoff.Matches(3, 4_000, false, 40_001));
        Assert.False((logoff with { Id = "" }).Matches(3, 4_000, false, 6_000));

        var logon = logoff with { SignedOut = false };
        Assert.True(logon.Matches(3, 4_000, true, 6_000));
        Assert.True(logon.AppliesTo(ReceiverMode.Presence, 3, 6_000));
        Assert.False(logon.AppliesTo(ReceiverMode.Presence, 4, 6_000));
        Assert.False(logon.AppliesTo(ReceiverMode.SignedOut, 3, 6_000));
    }
}
