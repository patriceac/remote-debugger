using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class DesktopGrantTests
{
    [Fact]
    public void EndingPreviewRequiresActiveLeaseAndPositiveShutdownInTheLostConsole()
    {
        Assert.True(AgentServer.EndingWindow(3, 3, 1000, 1100, 1200, true));
        Assert.False(AgentServer.EndingWindow(3, 3, 1000, 1100, 1200, false));
        Assert.False(AgentServer.EndingWindow(3, 4, 1000, 1100, 1200, true));
        Assert.False(AgentServer.EndingWindow(3, 3, 1000, 1200, 1200, true));
        Assert.False(AgentServer.EndingWindow(3, 3, 1000, 13000, 14000, true));
    }

    [Fact]
    public void LiveTransitionIsBoundToOneRecentWindowsChangeAndLogonUi()
    {
        var login = new WindowsConsoleChange(3, 10000, false, Guid.NewGuid().ToString("N"));
        Assert.True(AgentServer.MatchesTransition(login, 3, true, 9950, 10050));
        Assert.False(AgentServer.MatchesTransition(login, 4, true, 9950, 10050));
        Assert.False(AgentServer.MatchesTransition(login, 3, false, 9950, 10050));
        Assert.False(AgentServer.MatchesTransition(login, 3, true, 14000, 14005));
        Assert.False(AgentServer.MatchesTransition(login, 3, true, 9950, 23000));
        string image = Path.Combine(Environment.SystemDirectory, "LogonUI.exe");
        Assert.True(SignedOutDesktop.IsLogonUi(3, 3, image));
        Assert.False(SignedOutDesktop.IsLogonUi(3, 4, image));
        Assert.False(SignedOutDesktop.IsLogonUi(3, 3, Path.Combine(Environment.SystemDirectory, "consent.exe")));
        Assert.False(SignedOutDesktop.IsLogonUi(3, 3, @"C:\Temp\LogonUI.exe"));
    }

    [Fact]
    public void OnlyTheLostUsersLogoffCanBridgeToANewSignedOutConsole()
    {
        var logoff = new WindowsConsoleChange(3, 10000, true, Guid.NewGuid().ToString("N"));
        Assert.True(AgentServer.MatchesVideoSource(logoff, 3, 4, true));
        Assert.False(AgentServer.MatchesVideoSource(logoff, 3, 4, false));
        Assert.False(AgentServer.MatchesVideoSource(logoff, 2, 4, true));
        Assert.False(AgentServer.MatchesVideoSource(logoff, 3, 0, true));
        Assert.False(AgentServer.MatchesVideoSource(logoff with { SignedOut = false }, 3, 4, true));
    }

    [Fact]
    public void FirstRegisteredPipeCanArriveAfterLogonButCannotReplaceALostGrant()
    {
        var login = new ServiceConsole(3, ReceiverMode.Registered, 1, null);
        var owner = new VerifiedProcessIdentity(125, 10000, 1, "S-1-5-21-1001", @"C:\Program Files\RemoteDebugger\RemoteDebugger.exe");
        var attached = login with { Transport = new DesktopTransport("desktop", "proof", 123, owner, ServiceOwned: true) };
        Assert.False(AgentServer.RejectRegisteredRebind(login, false, attached));
        Assert.True(AgentServer.RejectRegisteredRebind(login, true, attached));
        Assert.True(AgentServer.RejectRegisteredRebind(attached, false, login));
        Assert.False(AgentServer.RejectRegisteredRebind(attached, true, login with { Generation = 4 }));
    }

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
    public void MachineToolsRequireAnApprovedWindowsControllerAndTheCurrentUserPipe()
    {
        var console = new ServiceConsole(3, ReceiverMode.Presence, 2, null);
        var user = new VerifiedProcessIdentity(125, 10000, 2, "S-1-5-21-1002", @"C:\Program Files\RemoteDebugger\RemoteDebugger.exe");
        var share = new DesktopTransport("desktop", "proof", 123, user, UserTools: true);
        Assert.True(AgentServer.CanUseSharedTools(console, share, true, true));
        Assert.False(AgentServer.CanUseSharedTools(console, share with { UserTools = false }, true, true));
        Assert.False(AgentServer.CanUseSharedTools(console, share, false, true));
        Assert.False(AgentServer.CanUseSharedTools(console, share, true, false));
        Assert.False(AgentServer.CanUseSharedTools(console with { SessionId = 3 }, share, true, true));
        Assert.False(AgentServer.CanUseSharedTools(console with { Mode = ReceiverMode.LockScreen }, share, true, true));
        Assert.False(AgentServer.CanUseSharedTools(console with { Mode = ReceiverMode.SignedOut }, share, true, true));
        Assert.True(AgentServer.IsDesktopTool("command", false));
        Assert.False(AgentServer.IsDesktopTool("maintenance.session", false));
        Assert.True(AgentServer.IsDesktopTool("maintenance.session", true));
        Assert.False(AgentServer.IsDesktopTool("maintenance.open", true));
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
