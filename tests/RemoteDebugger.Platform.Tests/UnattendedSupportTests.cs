using System.IO.Pipes;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class UnattendedSupportTests
{
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void OnlyDesktopHelperDefersHistoryPruningUntilFirstRecord(bool defer)
    {
        string root = Directory.CreateTempSubdirectory().FullName;
        try
        {
            string path = Path.Combine(root, "history.jsonl");
            File.WriteAllText(path, "{\"end\":\"2000-01-01T00:00:00Z\"}\n");
            using var maintenance = new MaintenanceSession(root);
            var operations = defer ? new Operations(root, maintenance, deferHistoryPrune: true) : new Operations(root, maintenance);
            using var resources = operations.Resources;
            Assert.Equal(defer, File.ReadAllText(path).Contains("2000-01-01"));
            operations.Record("new", "test", DateTimeOffset.UtcNow, true, null, Json.Element(null));
            Assert.Contains("\"new\"", Assert.Single(File.ReadAllLines(path)));
        }
        finally { Directory.Delete(root, recursive: true); }
    }

    [Fact]
    public void OnlyAnAbsentSignInSourceWakesSupervisionWithoutAConsoleChange()
    {
        foreach (var mode in Enum.GetValues<ReceiverMode>())
        {
            Assert.False(UnattendedSupportHost.NeedsSignInHelper(mode, running: true));
            Assert.Equal(mode is ReceiverMode.LockScreen or ReceiverMode.SignedOut,
                UnattendedSupportHost.NeedsSignInHelper(mode, running: false));
        }
    }

    [Fact]
    public void VideoLeaseAllowsOneColdStartAndOneReplacementOnlyAfterExit()
    {
        var lease = new UnattendedSupportHost.VideoWarmup(cold: true);
        Assert.False(lease.Needed(ReceiverMode.Disabled, false, 1000));
        Assert.False(lease.Needed(ReceiverMode.SignedOut, false, 1000));
        Assert.False(lease.Needed(ReceiverMode.LockScreen, false, 1000));
        Assert.False(lease.Needed(ReceiverMode.Presence, true, 1000));
        Assert.True(lease.Needed(ReceiverMode.Presence, false, 1000));
        lease.Consume();
        Assert.False(lease.Needed(ReceiverMode.Registered, false, 1000));
        var closing = new UnattendedSupportHost.VideoWarmup(cold: false);
        closing.Exited(1000, 0x40010004);
        Assert.False(closing.Needed(ReceiverMode.Presence, false, 1200));
        var logoff = new WindowsConsoleChange(3, 1400, true, "logoff");
        Assert.True(closing.Retiring(3, logoff, 1450));
        Assert.False(closing.Retiring(4, logoff, 1450));
        Assert.False(closing.Retiring(3, logoff, 2400));
        Assert.False(lease.Retiring(3, logoff, 1450));
        lease.Exited(1000, 1);
        Assert.False(lease.Needed(ReceiverMode.Presence, false, 1099));
        Assert.False(lease.Needed(ReceiverMode.Disabled, false, 1100));
        Assert.True(lease.Needed(ReceiverMode.Registered, false, 1100));
        lease.Consume();
        lease.Exited(1200, 1);
        Assert.False(lease.Needed(ReceiverMode.Presence, false, 1400));
    }

    [Fact]
    public void WarmSignInHelperRequiresTheSamePositiveConsoleAndAnUnexpiredViewerLease()
    {
        Assert.True(UnattendedSupportHost.VideoLeaseCurrent(2, 2, 5000, 4999));
        Assert.False(UnattendedSupportHost.VideoLeaseCurrent(2, 2, 5000, 5000));
        Assert.False(UnattendedSupportHost.VideoLeaseCurrent(2, 3, 5000, 4999));
        Assert.False(UnattendedSupportHost.VideoLeaseCurrent(0, 0, 5000, 4999));
    }

    [Fact]
    public void OnlyServiceDesktopAndPresenceCanAcceptWindowsLogoffWithoutEndingSupport()
    {
        const System.Windows.Forms.CloseReason logoff = System.Windows.Forms.CloseReason.WindowsShutDown;
        Assert.True(MainForm.AllowDesktopLogoff(logoff, true, false, false));
        Assert.True(MainForm.AllowDesktopLogoff(logoff, false, true, false));
        Assert.False(MainForm.AllowDesktopLogoff(logoff, false, false, false));
        Assert.False(MainForm.AllowDesktopLogoff(logoff, false, true, true));
        Assert.False(MainForm.AllowDesktopLogoff(System.Windows.Forms.CloseReason.UserClosing, false, true, false));
    }

    [Fact]
    public void ClockCanReturnOnlyAfterAnInterveningSignInFrame()
    {
        var clock = new SignedOutDesktop.ClockGuard();
        Assert.False(clock.Take(0));
        Assert.True(clock.Take(42));
        clock.FrameCaptured(41);
        Assert.False(clock.Take(42));
        clock.FrameCaptured(42);
        Assert.True(clock.Take(42));
    }

    [Fact]
    public void ClockDismissalRequiresTheWindowsImageInTheSameSession()
    {
        Assert.True(SignedOutDesktop.IsClock(2, 2, SignedOutDesktop.ClockImage));
        Assert.False(SignedOutDesktop.IsClock(2, 3, SignedOutDesktop.ClockImage));
        Assert.False(SignedOutDesktop.IsClock(2, 2, @"C:\Temp\LockApp.exe"));
        Assert.False(SignedOutDesktop.IsClock(2, 2, null));
    }

    [Fact]
    public void OnlyTheConfirmedLockedConsoleCanRequestDisplayPower()
    {
        Assert.True(SignedOutDesktop.CanWakeLockedDisplay(2, 2, true));
        Assert.False(SignedOutDesktop.CanWakeLockedDisplay(2, 3, true));
        Assert.False(SignedOutDesktop.CanWakeLockedDisplay(2, 2, null));
        Assert.False(SignedOutDesktop.CanWakeLockedDisplay(2, 2, false));
        Assert.False(SignedOutDesktop.CanWakeLockedDisplay(null, 2, true));
    }

    [Fact]
    public void ShowLockScreenHintOnlyWhileWaitingForWindows()
    {
        var delay = TimeSpan.FromSeconds(3);
        Assert.False(MainForm.WaitingForSignInFrame(true, false, TimeSpan.Zero));
        Assert.True(MainForm.WaitingForSignInFrame(true, false, delay));
        Assert.False(MainForm.WaitingForSignInFrame(true, true, delay));
        Assert.False(MainForm.WaitingForSignInFrame(false, false, delay));
    }

    [Fact]
    public void SignInRequiresTheSameIdleSignedOutReceiver()
    {
        string id = new('A', 64);
        bool Ready(string mode, bool busy = false, string? other = null) => MainForm.IsSignInReady(id,
            Json.Element(new { fingerprint = other ?? id, receiverMode = mode, busy, updating = false }));
        Assert.True(Ready("signedOut"));
        Assert.False(Ready("lockScreen"));
        Assert.False(Ready("presence"));
        Assert.False(Ready("signedOut", true));
        Assert.False(Ready("signedOut", other: new string('B', 64)));
    }

    [Fact]
    public void CaptureFailureRetriesWithoutRetryingAuthenticationFailures()
    {
        Assert.True(MainForm.IsRecoverableStreamFailure(new IOException()));
        Assert.True(MainForm.IsRecoverableStreamFailure(new RemoteOperationException("stream_failed", "Desktop switching")));
        Assert.True(MainForm.IsRecoverableStreamFailure(new RemoteOperationException("session_changed", "Desktop switching")));
        Assert.False(MainForm.IsRecoverableStreamFailure(new RemoteOperationException("access_denied", "Session ended")));
        Assert.False(MainForm.IsRecoverableStreamFailure(new InvalidOperationException()));
    }

    [Fact]
    public void ResumeIsOnlyOfferedAfterAutomaticRecoveryStopsInAHealthySession()
    {
        Assert.True(MainForm.ShouldOfferStreamResume(true, false, true, false));
        Assert.False(MainForm.ShouldOfferStreamResume(false, false, true, false));
        Assert.False(MainForm.ShouldOfferStreamResume(true, true, true, false));
        Assert.False(MainForm.ShouldOfferStreamResume(true, false, false, false));
        Assert.False(MainForm.ShouldOfferStreamResume(true, false, true, true));
    }

    [Fact]
    public void InteractiveHelperAllowsOnlyBoundedCaptureAlongsideInput()
    {
        var request = new Request(Guid.NewGuid().ToString(), "", "desktop.capture", Json.Element(new { monitor = 0 }));
        InteractiveInputBroker.ValidateRequest(request);
        InteractiveInputBroker.ValidateRequest(request with { Args = Json.Element(new { monitor = -1, fingerprint = new string('A', 64) }) });
        Assert.Throws<ArgumentException>(() => InteractiveInputBroker.ValidateRequest(request with { Args = Json.Element(new { monitor = -2 }) }));
        Assert.Throws<ArgumentException>(() => InteractiveInputBroker.ValidateRequest(request with { Args = Json.Element(new { fingerprint = "bad" }) }));
        Assert.Throws<ArgumentException>(() => InteractiveInputBroker.ValidateRequest(request with { Operation = "command" }));
    }

    [Fact]
    public void MissingUserSetupDoesNotDisableTheMachineReceiver()
        => Assert.Null(UnattendedSupport.CreateProfile(Path.Combine(Path.GetTempPath(), Guid.NewGuid().ToString("N")), true));

    [Fact]
    public void DisablingDoesNotReadPrivateCredentials()
        => Assert.Equal(new UnattendedProfile(false), UnattendedSupport.CreateProfile("invalid\0path", false));

    [Theory]
    [InlineData(true, 1, null, true)]
    [InlineData(false, 1, null, false)]
    [InlineData(true, 0, null, false)]
    [InlineData(true, -1, null, false)]
    [InlineData(true, 1, "S-1-5-21-1001", false)]
    public void OnlyAnEnabledSignedOutConsoleStartsASignedOutWorker(bool enabled, int session, string? user, bool expected)
        => Assert.Equal(expected, UnattendedSupportHost.ReceiverFor(enabled, session, user, "owner", true, null) == ReceiverMode.SignedOut);

    [Fact]
    public void MachinePresenceIsScopedToTheOtherConsoleUser()
    {
        const string owner = "S-1-5-21-1001", other = "S-1-5-21-1002";
        Assert.Equal(ReceiverMode.Presence, UnattendedSupportHost.ReceiverFor(true, 2, other, owner, true, false));
        Assert.Equal(ReceiverMode.Presence, UnattendedSupportHost.ReceiverFor(true, 2, other, owner, true, null));
        Assert.Equal(ReceiverMode.LockScreen, UnattendedSupportHost.ReceiverFor(true, 2, other, owner, true, true));
        Assert.Equal(ReceiverMode.LockScreen, UnattendedSupportHost.ReceiverFor(true, 2, owner, owner, true, true));
        Assert.Equal(ReceiverMode.Registered, UnattendedSupportHost.ReceiverFor(true, 2, owner, owner, true, false));
        Assert.Equal(ReceiverMode.Registered, UnattendedSupportHost.ReceiverFor(true, 2, owner, owner, true, null));
        Assert.Equal(ReceiverMode.Registered, UnattendedSupportHost.ReceiverFor(true, 2, owner, owner, false, true));
        Assert.Equal(ReceiverMode.Disabled, UnattendedSupportHost.ReceiverFor(false, 2, other, owner, true, true));
        Assert.Equal(ReceiverMode.Disabled, UnattendedSupportHost.ReceiverFor(true, 0, other, owner, true, true));
        Assert.Equal(ReceiverMode.Disabled, UnattendedSupportHost.ReceiverFor(true, 2, other, owner, false, true));
        Assert.True(AgentServer.AllowsPresenceRequest("admin.inspect"));
        Assert.True(AgentServer.AllowsPresenceRequest("admin.checkNow"));
        Assert.True(AgentServer.AllowsPresenceRequest("screen.stream"));
        Assert.True(AgentServer.AllowsPresenceRequest("maintenance.verifyRD"));
        Assert.True(AgentServer.AllowsPresenceRequest("maintenance.repairRD"));
        foreach (var operation in new[] { "admin.connect", "command", "maintenance.open", "maintenance.command", "maintenance.session", "maintenance.elevated", "power.issue", "update.begin", "file.download", "clipboard.read", "screen.lock" })
            Assert.False(AgentServer.AllowsPresenceRequest(operation));
        using var buffer = new CaptureBuffer(allowPrivileged: false);
        Assert.Equal(System.Diagnostics.Process.GetCurrentProcess().SessionId, buffer.RequiredConsoleSession);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task ScreenShareNeedsLocalConsentBeforeGrantingAccess(bool approve)
    {
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        var ct = deadline.Token;
        var name = Guid.NewGuid().ToString("N");
        using var server = new NamedPipeServerStream(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous);
        using var client = new NamedPipeClientStream(".", name, PipeDirection.InOut, PipeOptions.Asynchronous);
        await Task.WhenAll(server.WaitForConnectionAsync(ct), client.ConnectAsync(ct));
        var gate = new PairingGate();
        string ticket = new('A', 64), device = new('B', 64), build = new('C', 64);
        gate.OpenPrivate();
        using var exchange = new PairingExchange("controller", ticket, device, build);
        var request = new Request(name, "", "pair.v2", Json.Element(new { protocol = PairingExchange.Protocol,
            binarySha256 = build, round = exchange.Round1() }));
        bool granted = false, prompted = false;
        var pairing = PairingTransport.AcceptAsync(server, request, gate, device, (_, _) => granted = true,
            ct, ticket, _ => { prompted = true; return Task.FromResult(approve); });
        exchange.ReceiveRound1(RemoteClient.Require(await Wire.ReadAsync<Reply>(client, ct)).Deserialize<PakeMessage>(Json.Options)!);
        await Wire.WriteAsync(client, exchange.Round2(), ct);
        exchange.ReceiveRound2(await Wire.ReadAsync<PakeMessage>(client, ct));
        await Wire.WriteAsync(client, exchange.Round3(), ct);
        exchange.ReceiveRound3(await Wire.ReadAsync<PakeMessage>(client, ct));
        Assert.False(prompted);
        await Wire.WriteAsync(client, new { proof = exchange.Proof("controller") }, ct);
        var reply = await Wire.ReadAsync<Reply>(client, ct);
        if (approve) await pairing;
        else await Assert.ThrowsAsync<UnauthorizedAccessException>(() => pairing);
        Assert.True(prompted);
        Assert.Equal(approve, granted);
        Assert.Equal(approve, reply.Ok);
    }

    [Fact]
    public void ServiceConsoleDropsThePipeEvenWhenWindowsReusesTheSessionNumber()
    {
        var user = new VerifiedProcessIdentity(125, 10000, 1, "S-1-5-21-1001", @"C:\Program Files\RemoteDebugger\RemoteDebugger.exe");
        var pipe = new DesktopTransport("desktop", "proof", 123, user, ServiceOwned: true);
        var active = new ServiceConsole(3, ReceiverMode.Registered, 1, pipe);
        Assert.Equal(active, Json.Element(active).Deserialize<ServiceConsole>(Json.Options));
        Assert.Same(active, active.Observe(ReceiverMode.Registered, 1, false));
        var locked = active.Observe(ReceiverMode.LockScreen, 1, false);
        Assert.Null(locked.Transport);
        Assert.Same(pipe, locked.RegisteredPipe);
        Assert.Null(Json.Element(locked).Deserialize<ServiceConsole>(Json.Options)!.RegisteredPipe);
        var unlocked = locked.Observe(ReceiverMode.Registered, 1, false);
        Assert.Equal(active.Generation + 2, unlocked.Generation);
        Assert.Same(pipe, unlocked.Transport);
        Assert.Null(locked.Observe(ReceiverMode.Registered, 1, true).Transport);
        Assert.Null(locked.Observe(ReceiverMode.Registered, 2, false).Transport);
        foreach (var next in new[] { active.Observe(ReceiverMode.Registered, 1, true),
            active.Observe(ReceiverMode.Registered, 2, false), active.Observe(ReceiverMode.SignedOut, 1, false),
            active.Observe(ReceiverMode.Presence, 1, false), active.Observe(ReceiverMode.Disabled, 0, false) })
        {
            Assert.Equal(active.Generation + 1, next.Generation);
            Assert.Null(next.Transport);
        }
    }

    [Fact]
    public void BrokerRequiresTheExactSupervisedSystemProcess()
    {
        var expected = new VerifiedProcessIdentity(125, 10000, 1, UnattendedSupport.SystemSid, @"C:\Program Files\RemoteDebugger\RemoteDebugger.exe");
        Assert.True(UnattendedSupportHost.IsWorkerIdentity(expected, expected));
        var presence = expected with { SessionId = 0 };
        Assert.True(UnattendedSupportHost.IsWorkerIdentity(presence, presence));
        Assert.False(UnattendedSupportHost.IsWorkerIdentity(presence, expected));
        foreach (var other in new[] { expected with { ProcessId = 126 }, expected with { StartTicks = 10001 },
            expected with { SessionId = 2 }, expected with { UserSid = "S-1-5-21-1001" }, expected with { ExecutablePath = @"C:\Temp\RemoteDebugger.exe" } })
            Assert.False(UnattendedSupportHost.IsWorkerIdentity(other, expected));
        Assert.False(UnattendedSupportHost.IsWorkerIdentity(expected, null));
        var desktop = expected with { UserSid = "S-1-5-21-1001" };
        Assert.False(UnattendedSupportHost.IsWorkerIdentity(desktop, desktop));
    }

    [Fact]
    public void EnrollmentRequiresTheReceivingIdentityAndAnUnlockedPrivateSetup()
    {
        new UnattendedProfile(false).Validate();
        Assert.Throws<InvalidDataException>(() => new UnattendedProfile(true).Validate());
        using var rsa = RSA.Create(2048);
        var request = new CertificateRequest("CN=Unattended unit test", rsa, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        using var certificate = request.CreateSelfSigned(DateTimeOffset.UtcNow.AddDays(-1), DateTimeOffset.UtcNow.AddDays(1));
        var settings = new InternetSettings("https://relay.invalid", new string('A', 64), new string('B', 64), Guid.NewGuid().ToString("N"));
        var invitation = JsonSerializer.SerializeToUtf8Bytes(new { id = new string('C', 16), key = new string('D', 64) }, Json.Options);
        var old = new UnattendedProfile(true, certificate.Export(X509ContentType.Pfx), settings, invitation, Path.GetTempPath());
        var profile = old.WithoutSecrets();
        Assert.Equal(old.Certificate, profile.Certificate);
        Assert.Equal(settings.WithoutSecrets(), profile.Internet);
        profile.Validate();
        Assert.Throws<InvalidDataException>(() => (profile with { Certificate = certificate.Export(X509ContentType.Cert) }).Validate());
        Assert.Throws<InvalidDataException>(() => (profile with { Internet = null }).Validate());
        Assert.Throws<ArgumentException>(() => old.Validate());
        Assert.Throws<ArgumentException>(() => (old with { Internet = settings with { SecurityId = "" } }).WithoutSecrets());
    }
}
