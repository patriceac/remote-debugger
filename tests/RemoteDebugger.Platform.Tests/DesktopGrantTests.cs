using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class DesktopGrantTests
{
    [Fact]
    public void OnlyTheCurrentDesktopMayHandleInputAndTheOwnerAlwaysHandlesEnd()
    {
        Assert.True(AgentServer.MatchesDesktop(0, 3, 3)); // An older controller before the first switch.
        Assert.False(AgentServer.MatchesDesktop(0, 4, 3));
        Assert.False(AgentServer.MatchesDesktop(3, 4, 3));
        Assert.True(AgentServer.MatchesDesktop(4, 4, 3));
        Assert.True(AgentServer.OwnerOperation("session.heartbeat"));
        Assert.True(AgentServer.OwnerOperation("session.end"));
        Assert.False(AgentServer.DesktopRequestAllowed(ReceiverMode.Registered, "session.end"));
        Assert.False(AgentServer.DesktopRequestAllowed(ReceiverMode.Disabled, "ui.input"));
        Assert.False(AgentServer.DesktopRequestAllowed(ReceiverMode.SignedOut, "file.download"));
        Assert.False(AgentServer.DesktopRequestAllowed(ReceiverMode.LockScreen, "maintenance.elevated"));
        Assert.False(AgentServer.DesktopRequestAllowed(ReceiverMode.Presence, "maintenance.elevated"));
    }

    [Fact]
    public void DesktopRequiresAFreshGrantBoundToTheReceiverAndController()
    {
        var now = DateTimeOffset.UtcNow;
        var grant = new DesktopHandoff(new('A', 64), new('B', 64), new('C', 64), new('D', 64),
            now.AddSeconds(10), false, ControllerFingerprint: new('E', 64), DesktopGeneration: 1);
        bool Valid(DesktopHandoff value, bool signIn = false) =>
            AgentServer.ValidDesktopGrant(value, grant.Fingerprint, grant.BinaryHash, signIn, now);
        Assert.True(Valid(grant));
        Assert.False(Valid(grant with { DesktopGeneration = 0 }));
        Assert.False(Valid(grant with { ExpiresUtc = now }));
        Assert.False(Valid(grant with { ExpiresUtc = now.AddMinutes(1) }));
        Assert.False(Valid(grant with { Fingerprint = new('F', 64) }));
        Assert.False(Valid(grant with { BinaryHash = new('F', 64) }));
        Assert.False(Valid(grant with { ControllerFingerprint = null }));
        Assert.False(Valid(grant with { GrantHash = "" }));
        Assert.False(Valid(grant with { UpdateOnly = true }));
        using var phone = System.Security.Cryptography.ECDsa.Create(System.Security.Cryptography.ECCurve.NamedCurves.nistP256);
        var mobile = grant with { MobileKey = Convert.ToBase64String(phone.ExportSubjectPublicKeyInfo()) };
        Assert.True(Valid(mobile));
        Assert.False(Valid(mobile, signIn: true));
    }
}
