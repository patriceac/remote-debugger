using Xunit;
using System.Text.Json;

namespace RemoteDebugger.Platform.Tests;

public sealed class NativeHandoffTests
{
    [Fact]
    public void AlternateLoginUsesOnlyCurrentVerifiedMachinePresence()
    {
        var network = new InternetSettings("https://example.test", SecurityId: new string('A', 32), GroupId: new string('B', 64));
        var scope = WindowsSharing.Scope(network, new string('F', 64));
        Assert.Equal("E5864929C7FDBDDDF33316CC62F337912D6B00A253AE7050AE0C805ED49BF8E4", scope);
        byte[] Record(bool ready) => JsonSerializer.SerializeToUtf8Bytes(new { pid = 123, sessionId = 2, scope, ready });
        int checkedPid = 0;
        Assert.Equal(scope, MainForm.VerifiedMachineScope(Record(true), 2, 2, pid => checkedPid = pid));
        Assert.Equal(123, checkedPid);
        static void Reject(int _) => throw new UnauthorizedAccessException();
        Assert.Null(MainForm.VerifiedMachineScope(Record(true), 2, 3, Reject));
        Assert.Null(MainForm.VerifiedMachineScope(Record(true), 3, 3, Reject));
        Assert.Null(MainForm.VerifiedMachineScope(Record(false), 2, 2, Reject));
        Assert.Throws<UnauthorizedAccessException>(() => MainForm.VerifiedMachineScope(Record(true), 2, 2, Reject));
    }

    [Fact]
    public void ColdPairingCannotFollowALockOrAnotherLogin()
    {
        var original = new ServiceConsole(7, ReceiverMode.Registered, 2, null);
        Assert.True(original.IsRegisteredLogin(7, 2));
        Assert.False(original.IsRegisteredLogin(7, 3));
        Assert.False(original.Observe(ReceiverMode.Registered, 2, loginChanged: true).IsRegisteredLogin(7, 2));
        Assert.False((original with { Mode = ReceiverMode.LockScreen }).IsRegisteredLogin(7, 2));
        Assert.False((original with { Mode = ReceiverMode.Presence }).IsRegisteredLogin(7, 2));
    }
}
