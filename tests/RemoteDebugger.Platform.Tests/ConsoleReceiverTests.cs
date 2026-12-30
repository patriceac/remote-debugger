using System.IO.Pipes;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class ConsoleReceiverTests
{
    [Fact]
    public void RegisteredHelperRecognizesOnlyTheExactBrokerLaunch()
    {
        const string root = @"C:\Users\alice\AppData\Local\RemoteDebugger";
        string[] exact = ["--startup", "--data-root", root, "--local-request"];
        Assert.True(ConsoleShare.RegisteredLaunch(exact, root));
        Assert.False(ConsoleShare.RegisteredLaunch(exact, root + "2"));
        Assert.False(ConsoleShare.RegisteredLaunch([.. exact, "--enable-support"], root));
        Assert.False(ConsoleShare.RegisteredLaunch(["--machine-startup", "--local-request"], root));
        Assert.False(ConsoleShare.RegisteredLaunch(["--startup"], root));
    }

    [Fact]
    public void RegisteredHelperAcceptsOnlyItsOwnOrdinaryServiceDesktop()
    {
        var caller = new VerifiedProcessIdentity(19, 100, 8, "S-1-5-21-555", "RemoteDebugger.exe");
        var pipe = new DesktopTransport("user", "proof", 7, caller, ServiceOwned: true);
        Assert.True(ConsoleShare.RegisteredTransport(pipe, caller));
        Assert.False(ConsoleShare.RegisteredTransport(null, caller));
        Assert.False(ConsoleShare.RegisteredTransport(pipe with { ServiceOwned = false }, caller));
        Assert.False(ConsoleShare.RegisteredTransport(pipe with { PendingRestartBinding = "pending" }, caller));
        Assert.False(ConsoleShare.RegisteredTransport(pipe with { UserTools = true }, caller));
        Assert.False(ConsoleShare.RegisteredTransport(pipe, caller with { StartTicks = 101 }));
        Assert.False(ConsoleShare.RegisteredTransport(pipe, caller with { SessionId = 9 }));
        Assert.False(ConsoleShare.RegisteredTransport(pipe, caller with { UserSid = "S-1-5-21-666" }));
    }

    [Fact]
    public void LockedStandbyPumpsMessagesWithoutShowingOrApprovingTheNotice()
    {
        using var notice = new SupportConnectionNotice();
        var incoming = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var limit = new CancellationTokenSource(3000);
        using var expiry = limit.Token.Register(() => incoming.TrySetCanceled());
        bool shown = false;
        notice.Shown += (_, _) => shown = true;
        notice.HandleCreated += (_, _) => notice.BeginInvoke(() => incoming.TrySetResult());
        ConsoleShare.WarmLockedNotice(notice, incoming.Task);
        Assert.True(incoming.Task.IsCompletedSuccessfully);
        Assert.True(notice.IsHandleCreated);
        Assert.False(shown || notice.Visible || notice.AccessApproved);
    }

    [Fact]
    public async Task ShareHandshakeDoesNotRequireTheNoticeMessageLoop()
    {
        using var limit = new CancellationTokenSource(3000);
        string name = Guid.NewGuid().ToString("N");
        using var service = new NamedPipeServerStream(name, PipeDirection.Out, 1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
        using var helper = new NamedPipeClientStream(".", name, PipeDirection.In, PipeOptions.Asynchronous);
        await Task.WhenAll(service.WaitForConnectionAsync(limit.Token), helper.ConnectAsync(limit.Token));
        var saved = SynchronizationContext.Current;
        using var ui = new System.Windows.Forms.WindowsFormsSynchronizationContext();
        Task<ConsoleShareRequest> incoming;
        try { SynchronizationContext.SetSynchronizationContext(ui); incoming = ConsoleShare.ReadRequestAsync(helper, limit.Token); }
        finally { SynchronizationContext.SetSynchronizationContext(saved); }
        var request = new ConsoleShareRequest(new("pipe", "proof", 4, new(5, 6, 1, "sid", "rd")), false, null);
        await Wire.WriteAsync(service, request, limit.Token);
        Assert.Equal(request, await incoming.WaitAsync(limit.Token));
    }

    [Fact]
    public async Task ClosingTheStandbyPipeNeverGrantsADesktop()
    {
        using var limit = new CancellationTokenSource(3000);
        string name = Guid.NewGuid().ToString("N");
        using var service = new NamedPipeServerStream(name, PipeDirection.Out, 1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
        using var helper = new NamedPipeClientStream(".", name, PipeDirection.In, PipeOptions.Asynchronous);
        await Task.WhenAll(service.WaitForConnectionAsync(limit.Token), helper.ConnectAsync(limit.Token));
        var pending = ConsoleShare.ReadRequestAsync(helper, CancellationToken.None);
        service.Dispose();
        await Assert.ThrowsAnyAsync<IOException>(() => pending.WaitAsync(limit.Token));
    }

    [Fact]
    public void UnlockPreparationRequiresTheExactLockedConsole()
    {
        Assert.True(ConsoleShareBroker.MatchesLockedConsole(2, "user", (2, "user"), true));
        Assert.False(ConsoleShareBroker.MatchesLockedConsole(2, "user", (2, "other"), true));
        Assert.False(ConsoleShareBroker.MatchesLockedConsole(2, "user", (3, "user"), true));
        Assert.False(ConsoleShareBroker.MatchesLockedConsole(2, "user", (2, "user"), null));
        Assert.False(ConsoleShareBroker.MatchesLockedConsole(2, "user", (2, "user"), false));
        Assert.False(ConsoleShareBroker.MatchesLockedConsole(0, null, (0, null), true));
    }

    [Fact]
    public void EnrolledLoginWithoutAUsableProfileStartsTheAppWithoutDuplicatingTheMachineTray()
    {
        Assert.True(UnattendedSupportHost.NeedsDesktop(ReceiverMode.Registered, true, true));
        Assert.True(UnattendedSupportHost.NeedsDesktop(ReceiverMode.Disabled, true, false));
        Assert.False(UnattendedSupportHost.NeedsDesktop(ReceiverMode.Disabled, true, true)); // Owner opted out.
        Assert.False(UnattendedSupportHost.NeedsDesktop(ReceiverMode.Disabled, false, false));
        Assert.False(UnattendedSupportHost.NeedsDesktop(ReceiverMode.Presence, true, false));
        Assert.False(UnattendedSupportHost.NeedsDesktop(ReceiverMode.LockScreen, true, false));
    }

    [Fact]
    public void AutomaticDesktopLaunchRequiresNoPersonalShortcutAndRespectsWindowsOptOut()
    {
        Assert.True(UnattendedSupportHost.StartupAllowed(null));
        Assert.True(UnattendedSupportHost.StartupAllowed(new byte[] { 2, 0, 0, 0 }));
        Assert.False(UnattendedSupportHost.StartupAllowed(new byte[] { 3, 0, 0, 0 }));
        Assert.False(UnattendedSupportHost.StartupAllowed(new byte[] { 7, 0, 0, 0 }));
        Assert.False(UnattendedSupportHost.StartupAllowed(Array.Empty<byte>()));
    }

    [Fact]
    public void AlternateLoginShowsReadinessOnlyForAnIdleListeningReceiver()
    {
        Assert.True(UnattendedSupport.ShowIdleTray(true, true, true, false));
        Assert.False(UnattendedSupport.ShowIdleTray(false, true, true, false));
        Assert.False(UnattendedSupport.ShowIdleTray(true, false, true, false));
        Assert.False(UnattendedSupport.ShowIdleTray(true, true, false, false));
        Assert.False(UnattendedSupport.ShowIdleTray(true, true, true, true));
        Assert.False(UnattendedSupportHost.PresenceStartupTimedOut(0, 60_000)); // Already reported startup
        Assert.False(UnattendedSupportHost.PresenceStartupTimedOut(45_000, 44_999));
        Assert.True(UnattendedSupportHost.PresenceStartupTimedOut(45_000, 45_000));
    }

    [Fact]
    public void MachineSharingIsExplicitAndBoundToTheReceiverAndPrivateNetwork()
    {
        var network = new InternetSettings("https://test.invalid", SecurityId: Guid.NewGuid().ToString("N"), GroupId: new string('A', 64));
        string device = new string('B', 64);
        var scope = WindowsSharing.Scope(network, device);
        Assert.NotNull(scope);
        Assert.False(WindowsSharing.Matches(null, null));
        Assert.False(WindowsSharing.Matches(scope, null));
        Assert.True(WindowsSharing.Matches(scope, scope));
        Assert.Null(WindowsSharing.Scope(network with { SecurityId = "" }, device));
        Assert.Null(WindowsSharing.Scope(network, null));
        Assert.False(WindowsSharing.Matches(WindowsSharing.Scope(network with { GroupId = new string('C', 64) }, device), scope));
        Assert.False(WindowsSharing.Matches(WindowsSharing.Scope(network, new string('D', 64)), scope));
        var shares = new ConsoleShareBroker();
        shares.Remember(2, "user", "controller", 0, scope);
        Assert.False(shares.IsApproved(2, "user", "controller"));
    }

    [Fact]
    public void ApprovalOnlyAppliesToTheSameControllerAndUninterruptedWindowsSession()
    {
        var shares = new ConsoleShareBroker();
        Assert.False(shares.IsApproved(2, "user", "controller"));
        shares.Remember(2, "user", "controller", 0);
        Assert.True(shares.IsApproved(2, "user", "controller"));
        Assert.False(shares.IsApproved(2, "user", "other"));
        Assert.False(shares.IsApproved(2, "other", "controller"));
        Assert.False(shares.IsApproved(3, "user", "controller"));
        shares.Reset();
        Assert.False(shares.IsApproved(2, "user", "controller"));
        Assert.Throws<UnauthorizedAccessException>(() => shares.Remember(2, "user", "controller", 0));
    }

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
