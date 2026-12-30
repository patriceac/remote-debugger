using System.Text.Json;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class ConnectedCliTests
{
    [Fact]
    public void NativeViewerConnectionDoesNotFallBackToManagedTransport()
    {
        var original = new Connection("mock", 443, new string('A', 64), new string('B', 64));
        Assert.DoesNotContain("nativeLease", Json.Text(original));
        var stored = Json.Text(original with { NativeLease = new string('C', 32) });
        Assert.Contains("nativeLease", stored);
        var saved = JsonSerializer.Deserialize<Connection>(stored, Json.Options)!;
        Assert.Throws<InvalidOperationException>(() => new RemoteClient(saved));
    }

    [Fact]
    public void ReconnectedReceiverCannotBeEndedWithAnInterruptedSnapshot()
    {
        var session = new SupportSession();
        session.Pair(true);
        session.Disconnect();
        var stale = session.Snapshot;
        session.Observe();
        Assert.False(session.TryEnd(stale));
        Assert.True(session.Snapshot.Connected);
        session.Disconnect();
        Assert.True(session.TryEnd(session.Snapshot));
        Assert.False(session.Snapshot.HasPaired);
    }

    [Fact]
    public async Task LocalCommandsRejectUnscopedActionsBeforeOpeningAnyConnection()
    {
        var request = Json.Element(new { operation = "local.end_support", args = new { role = "receiver", sessionId = new string('A', 64) } });
        var reply = await ConnectedCli.ExecuteAsync(request, () => throw new Exception("Loaded a remote profile"), default);
        Assert.Equal("invalid_request", reply.Error);
        Assert.Contains("local_status", reply.Message);
    }

    [Fact]
    public async Task LocalConnectionRequiresOneDeviceIdAndTheCurrentDesktopTarget()
    {
        var list = new LocalCommand(Guid.NewGuid().ToString(), "local.devices", "local-" + Guid.NewGuid().ToString("N"), "", "", "", 60);
        list.Validate();
        var phone = new Peer("Pixel", "192.168.1.16", 45832, Safety.Hash("test"), "RD-1234-5678-90AB-CDEF", "android");
        string Choice(Peer peer) => Assert.Single(MainForm.LocalDevices(list.TargetId, [peer])).DeviceId;
        var connect = list with { Operation = "local.connect", DeviceId = Choice(phone) };
        Assert.NotEqual(connect.DeviceId, Choice(phone with { Fingerprint = Safety.Hash("other") }));
        Assert.NotEqual(connect.DeviceId, Choice(phone with { SupportId = "RD-0000-0000-0000-0000" }));
        connect.Validate();
        Assert.Throws<ArgumentException>(() => (list with { TargetId = "" }).Validate());
        Assert.Throws<ArgumentException>(() => (list with { DeviceId = connect.DeviceId }).Validate());
        Assert.Throws<ArgumentException>(() => (connect with { DeviceId = new string('a', 64) }).Validate());
        Assert.Throws<ArgumentException>(() => (connect with { DeviceId = "" }).Validate());
        var request = Json.Element(new { connect.Operation, connect.TargetId, args = new { connect.DeviceId, host = "unexpected" } });
        var reply = await ConnectedCli.ExecuteAsync(request, () => throw new Exception("Loaded a remote profile"), default);
        Assert.Equal("invalid_request", reply.Error);
    }

    [Fact]
    public void WindowsChoiceSurvivesRouteChangesButNotANewInvitationOrDesktop()
    {
        var pc = new Peer("Desktop", "192.168.1.15", 45832, Safety.Hash("pc"), "RD-1234-5678-90AB-CDEF");
        var lan = Assert.Single(MainForm.LocalDevices("desktop", [pc]));
        Assert.Equal("windows", lan.Platform);
        string Choice(Peer peer) => Assert.Single(MainForm.LocalDevices("desktop", [peer])).DeviceId;
        Assert.Equal(lan.DeviceId, Choice(pc with { Host = pc.SupportId, Port = 443, Platform = "windows" }));
        Assert.NotEqual(lan.DeviceId, Choice(pc with { Platform = "android" }));
        Assert.NotEqual(lan.DeviceId, Choice(pc with { SupportId = "RD-0000-0000-0000-0000" }));
        Assert.NotEqual(lan.DeviceId, Assert.Single(MainForm.LocalDevices("restarted", [pc])).DeviceId);
        Assert.Empty(MainForm.LocalDevices("desktop", [pc with { Host = "" }, pc with { Fingerprint = "" }, pc with { SupportId = "" }]));
    }

    [Fact]
    public async Task StoredReportsAreAvailableWithoutLoadingOrContactingARemoteConnection()
    {
        string root = Path.Combine(Path.GetTempPath(), "rd-reports-" + Guid.NewGuid().ToString("N"));
        try
        {
            var log = new IncidentLog(root);
            log.Record("update_failed", new("offline-pc", "controller", "1.0"), incident: true);
            var request = Json.Element(new { id = Guid.NewGuid().ToString(), operation = "reports", args = new { } });
            var reply = await ConnectedCli.ExecuteAsync(request, () => throw new InvalidOperationException("Must not connect"), default, () => log);
            Assert.True(reply.Ok);
            Assert.Equal("local-reports", reply.TargetId);
            Assert.Equal("offline-pc", reply.Data.GetProperty("reports")[0].GetProperty("machine").GetString());
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }

    private sealed class Remote : IConnectedRemote
    {
        public string ConnectionId { get; set; } = new('A', 64);
        public bool IsAndroid { get; init; }
        public bool InputAllowed { get; set; }
        public bool Applied { get; set; } = true;
        public int Pid { get; set; } = 123;
        public long DesktopGeneration { get; set; }
        public bool Connected { get; set; } = true;
        public bool Ready { get; set; } = true;
        public bool Matched { get; set; } = true;
        public int ExitCode { get; set; }
        public bool CancelCommand { get; set; }
        public bool DenyCommand { get; init; }
        public bool ControllerAuthorized { get; set; } = true;
        public List<(string Operation, string Id, JsonElement Args)> Calls { get; } = [];
        public Task<Reply> CallAsync(string op, object args, CancellationToken ct, string id, int seconds)
        {
            if (!ControllerAuthorized) throw new UnauthorizedAccessException("Controller authority was revoked.");
            Calls.Add((op, id, Json.Element(args)));
            if (op == "command" && CancelCommand) throw new OperationCanceledException();
            if (op == "command" && DenyCommand)
                return Task.FromResult(Reply.Failure(id, "permission_denied", "Windows denied access."));
            object data = op switch
            {
                "session.heartbeat" when IsAndroid => new { machine = "PHONE", platform = "android", inputAllowed = InputAllowed,
                    session = new { connected = Connected, ready = true } },
                "ui.input" => new { applied = Applied },
                "screenshot" => new { data = "jpeg" },
                "session.heartbeat" => new { session = new { connected = Connected, ready = Ready, startedUtc = "2026-09-20T12:00:00Z" }, binaryMatched = Matched, processId = Pid, DesktopGeneration },
                "status" => new { machine = "TEST-PC", processId = Pid },
                "command" => new { exitCode = ExitCode, stdout = "result", stderr = "" },
                _ => new { }
            };
            return Task.FromResult(Reply.Success(id, data));
        }
        public Task<JsonElement> UploadAsync(string local, string remote, CancellationToken ct) => throw new NotSupportedException();
        public Task<JsonElement> DownloadAsync(string remote, string local, CancellationToken ct) => throw new NotSupportedException();
    }

    private static Task<ConnectedReply> Call(Remote remote, string operation = "status", string? targetId = null, object? args = null, string? id = null) =>
        ConnectedCli.ExecuteAsync(Json.Element(new { id = id ?? Guid.NewGuid().ToString(), operation, targetId, args = args ?? new { }, timeoutSeconds = 30 }), () => remote, default);

    [Fact]
    public async Task AndroidGrantAllowsViewingButChecksTouchPermissionAndPlatformOnEachAction()
    {
        var phone = new Remote { IsAndroid = true };
        var status = await Call(phone);
        Assert.True(status.Ok);
        Assert.Equal("android", status.Data.Str("platform"));
        Assert.False(status.Data.GetProperty("inputAllowed").GetBoolean());
        Assert.Equal("jpeg", (await Call(phone, "screenshot", status.TargetId)).Data.Str("data"));
        Assert.Equal("unsupported", (await Call(phone, "system", status.TargetId)).Error);
        var home = new { key = "home" };
        Assert.Equal("input_disabled", (await Call(phone, "android.key", status.TargetId, home)).Error);
        Assert.DoesNotContain(phone.Calls, c => c.Operation is "ui.input" or "system");
        phone.InputAllowed = true;
        Assert.True((await Call(phone, "android.key", status.TargetId, home)).Ok);
        Assert.Equal("home", phone.Calls.Last().Args.Str("action"));
        phone.ConnectionId = new('B', 64);
        Assert.Equal("target_changed", (await Call(phone, "android.key", status.TargetId, home)).Error);
        var pc = new Remote();
        Assert.Equal("unsupported", (await Call(pc, "android.key", (await Call(pc)).TargetId, home)).Error);
        Assert.DoesNotContain(pc.Calls, c => c.Operation == "ui.input");
    }

    [Fact]
    public async Task AndroidInputForwardsNativeGesturesAndRequiresAcceptance()
    {
        var phone = new Remote { IsAndroid = true, InputAllowed = true };
        var target = (await Call(phone)).TargetId;
        var layoutId = Guid.NewGuid().ToString();
        var tap = new { layoutId, strokes = new[] { new { start = 0, duration = 80, points = new[] { new[] { 10, 20 } } } } };
        Assert.True((await Call(phone, "android.touch", target, tap)).Ok);
        Assert.Equal("touch", phone.Calls.Last().Args.Str("kind"));
        Assert.Equal(layoutId, phone.Calls.Last().Args.Str("layoutId"));
        Assert.True((await Call(phone, "android.text", target, new { text = " été " })).Ok);
        Assert.Equal(" été ", phone.Calls.Last().Args.Str("text"));
        Assert.True((await Call(phone, "android.key", target, new { key = "enter" })).Ok);
        Assert.Equal(["keyDown", "keyUp"], phone.Calls.Last().Args.GetProperty("events").EnumerateArray().Select(e => e.Str("kind")));
        phone.Applied = false;
        Assert.Equal("input_rejected", (await Call(phone, "android.touch", target, tap)).Error);
        Assert.Equal(4, phone.Calls.Count(c => c.Operation == "ui.input"));
    }

    [Fact]
    public async Task ReadyWindowsSessionRunsAcrossBuildsWithoutSynchronizing()
    {
        var remote = new Remote { Matched = false };
        var reply = await Call(remote);
        Assert.True(reply.Ok);
        Assert.Equal("TEST-PC", reply.Machine);
        Assert.StartsWith(remote.ConnectionId + ".", reply.TargetId);
        Assert.True(reply.Data.GetProperty("ready").GetBoolean());
        Assert.False(reply.Data.GetProperty("binaryMatched").GetBoolean());
        Assert.Equal(["session.heartbeat", "status"], remote.Calls.Select(c => c.Operation));
        Assert.True((await Call(remote, "system", reply.TargetId)).Ok);
        Assert.DoesNotContain(remote.Calls, c => c.Operation.StartsWith("update.", StringComparison.Ordinal));
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task ChangingComputerOrAgentProcessPreventsCommand(bool changeProcess)
    {
        var remote = new Remote();
        string target = (await Call(remote)).TargetId!;
        remote.Calls.Clear();
        if (changeProcess) remote.Pid++; else remote.ConnectionId = new('B', 64);
        var reply = await Call(remote, "maintenance.session", target, new { file = "whoami.exe", arguments = Array.Empty<string>() });
        Assert.False(reply.Ok);
        Assert.Equal("target_changed", reply.Error);
        Assert.DoesNotContain(remote.Calls, c => c.Operation is "command" or "maintenance.session");
        if (!changeProcess) Assert.Empty(remote.Calls);
    }

    [Theory]
    [InlineData("command", "{\"file\":\"whoami.exe\",\"arguments\":\"invalid\"}")]
    [InlineData("maintenance.session", "{}")]
    [InlineData("maintenance.elevated", "{}")]
    [InlineData("session.end", "{}")]
    [InlineData("pair", "{}")]
    [InlineData("status", "{\"unexpected\":true}")]
    [InlineData("ui.input", "{\"kind\":\"system\",\"action\":\"home\"}")]
    [InlineData("android.key", "{\"key\":\"unsupported\"}")]
    [InlineData("android.touch", "{\"layoutId\":\"865a2462-b02f-4dc7-b200-06e18221958d\",\"strokes\":[]}")]
    public async Task InvalidRequestsAreRejectedBeforeLoadingAnyConnection(string operation, string args)
    {
        bool loaded = false;
        var reply = await ConnectedCli.ExecuteAsync(Json.Element(new { operation, args = JsonSerializer.Deserialize<JsonElement>(args) }),
            () => { loaded = true; return new Remote(); }, default);
        Assert.False(reply.Ok);
        Assert.Equal("invalid_request", reply.Error);
        Assert.False(loaded);
    }

    [Theory]
    [InlineData(false, true)]
    [InlineData(true, false)]
    public async Task DisconnectedOrUnreadySessionCannotRun(bool connected, bool ready)
    {
        var remote = new Remote();
        string target = (await Call(remote)).TargetId!;
        remote.Calls.Clear(); remote.Connected = connected; remote.Ready = ready;
        var reply = await Call(remote, "maintenance.session", target, new { file = "whoami.exe", arguments = Array.Empty<string>() });
        Assert.False(reply.Ok);
        Assert.Equal("not_connected", reply.Error);
        Assert.DoesNotContain(remote.Calls, c => c.Operation is "command" or "maintenance.session" or "update.open");
    }

    [Fact]
    public async Task SwitchingWindowsUsersInvalidatesThePreviousCommandTarget()
    {
        var remote = new Remote { DesktopGeneration = 1 };
        var target = (await Call(remote)).TargetId;
        remote.DesktopGeneration++;
        var reply = await Call(remote, "command", target, new { file = "whoami.exe", arguments = Array.Empty<string>() });
        Assert.Equal("target_changed", reply.Error);
        Assert.DoesNotContain(remote.Calls, c => c.Operation is "command" or "maintenance.session");
    }

    [Theory]
    [InlineData("command")]
    [InlineData("maintenance.session")]
    public async Task CommandKeepsExactArgumentsAndRetryIdAndReportsExitFailure(string operation)
    {
        var remote = new Remote { ExitCode = 7 };
        string target = (await Call(remote)).TargetId!, id = Guid.NewGuid().ToString();
        string[] arguments = ["a b", "\"quoted\"", "$env:USERNAME", "é"];
        var reply = await Call(remote, operation, target, new { file = "tool.exe", arguments }, id);
        Assert.False(reply.Ok); Assert.True(reply.RpcOk); Assert.Equal(7, reply.ExitCode);
        await Call(remote, operation, target, new { file = "tool.exe", arguments }, id);
        var commands = remote.Calls.Where(c => c.Operation is "maintenance.session" or "command").ToArray();
        Assert.Equal(2, commands.Length);
        Assert.All(commands, call => { Assert.Equal("command", call.Operation); Assert.Equal(id, call.Id); Assert.Equal(arguments, call.Args.Strings("arguments")); });
    }

    [Theory]
    [InlineData("command")]
    [InlineData("maintenance.session")]
    public async Task CancellationRequestsCancellationOfTheOriginalCommand(string operation)
    {
        var remote = new Remote { CancelCommand = true };
        string target = (await Call(remote)).TargetId!, id = Guid.NewGuid().ToString();
        var reply = await Call(remote, operation, target, new { file = "tool.exe", arguments = Array.Empty<string>() }, id);
        Assert.Equal("cancelled_or_timeout", reply.Error);
        Assert.Equal(id, Assert.Single(remote.Calls, c => c.Operation == "cancel").Args.Str("id"));
    }

    [Fact]
    public async Task DeniedUserCommandNeverRetriesWithElevatedPrivileges()
    {
        var remote = new Remote { DenyCommand = true };
        string target = (await Call(remote)).TargetId!;
        var reply = await Call(remote, "command", target, new { file = "whoami.exe", arguments = Array.Empty<string>() });
        Assert.False(reply.Ok);
        Assert.Equal("permission_denied", reply.Error);
        Assert.Single(remote.Calls, c => c.Operation == "command");
        Assert.DoesNotContain(remote.Calls, c => c.Operation.StartsWith("maintenance.", StringComparison.Ordinal));
    }

    [Fact]
    public async Task MissingProfileIsAnExplicitNoSessionResult()
    {
        var reply = await ConnectedCli.ExecuteAsync(Json.Element(new { operation = "status" }), () => throw new FileNotFoundException(), default);
        Assert.False(reply.Ok); Assert.Equal("not_connected", reply.Error);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task MissingOrRevokedControllerAuthorityIsAnExplicitAccessDenial(bool duringLoad)
    {
        var remote = new Remote { ControllerAuthorized = false };
        var reply = await ConnectedCli.ExecuteAsync(Json.Element(new { operation = "status" }),
            () => duringLoad ? throw new UnauthorizedAccessException("Controller authority is missing.") : remote, default);
        Assert.False(reply.Ok);
        Assert.Equal("access_denied", reply.Error);
        Assert.Empty(remote.Calls);
    }

    [Fact]
    public async Task MissingAgentIdentityCannotProduceATarget()
    {
        var reply = await Call(new Remote { Pid = 0 });
        Assert.False(reply.Ok); Assert.Equal("invalid_reply", reply.Error); Assert.Null(reply.TargetId);
    }
}
