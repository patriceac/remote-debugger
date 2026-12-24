using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class ConsoleReceiverTests
{
    [Fact]
    public void OnlyTheRegisteredReceiverYieldsAndReclaimsOnConsoleSwitch()
    {
        Assert.False(MainForm.ConsoleReceiverChangeDue(0, 3, hasReceiver: true, paused: false));
        Assert.False(MainForm.ConsoleReceiverChangeDue(2, 2, hasReceiver: true, paused: false)); // Lock or unlock
        Assert.False(MainForm.ConsoleReceiverChangeDue(2, uint.MaxValue, hasReceiver: true, paused: false));
        Assert.True(MainForm.ConsoleReceiverChangeDue(2, 3, hasReceiver: true, paused: false));
        Assert.False(MainForm.ConsoleReceiverChangeDue(2, 3, hasReceiver: false, paused: true));
        Assert.True(MainForm.ConsoleReceiverChangeDue(2, 2, hasReceiver: false, paused: true));
        Assert.False(MainForm.ConsoleReceiverChangeDue(2, 2, hasReceiver: false, paused: false)); // Explicitly stopped
        Assert.True(MainForm.ConsoleReceiverChangeDue(2, 2, hasReceiver: true, paused: true)); // Finish revoking first
    }
}
