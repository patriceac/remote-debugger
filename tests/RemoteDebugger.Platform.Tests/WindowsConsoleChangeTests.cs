using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class WindowsConsoleChangeTests
{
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
