using System.Buffers.Binary;
using System.Text.Json;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

public sealed class SavedConnectionResumeTests
{
    [Theory]
    [InlineData("8.8.8.8", "1.1.1.1", true)]
    [InlineData("8.8.8.8", "8.8.8.8", false)]
    [InlineData("100.64.0.5", "1.1.1.1", false)]
    [InlineData("8.8.8.8", "192.168.1.2", false)]
    [InlineData("::1", "1.1.1.1", false)]
    public void PhoneCallbackRequiresTwoDistinctPublicAddresses(string host, string controller, bool expected)
    {
        var offers = Json.Element(new { reverse = new { host, controller } });
        Assert.Equal(expected, RemoteClient.ReadPhoneOffer(offers).HasValue);
    }

    [Fact]
    public async Task PhoneWithCallbackOfferQuicklyMovesPastStaleLanToAuthenticatedWan()
    {
        var target = Target(new('a', 64), new('b', 64)) with { Platform = "android" };
        var lan = new DirectEndpoint("127.0.0.1", 45832);
        var wan = new DirectEndpoint("8.8.8.8", 45832);
        var attempts = new List<string>();
        var client = new RemoteClient(target, async (route, ct) =>
        {
            if (route.RelayUrl.Length > 0) return new ReplyStream(r => Reply.Success(r.Id,
                new { candidates = new[] { lan }, wan, reverse = new { host = wan.Host, controller = "1.1.1.1" } }));
            attempts.Add(route.Host);
            if (route.Host == lan.Host) await Task.Delay(Timeout.Infinite, ct);
            return new ReplyStream(r => Reply.Success(r.Id, new { }));
        }) { AdminRoot = Path.Combine(Path.GetTempPath(), Guid.NewGuid().ToString("N")) };

        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(3));
        await client.PreferDirectAtSessionStartAsync(deadline.Token);
        Assert.Equal(new[] { lan.Host, wan.Host }, attempts);
        Assert.Equal(wan.Host, client.Connection.DirectHost);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task TemporaryWanRequiresAnAuthenticatedProbeAndNeverReplacesSavedSettings(bool reachable)
    {
        string root = NewRoot();
        try
        {
            Assert.True(AutomaticWan.Enabled(root));
            AutomaticWan.SetEnabled(root, false);
            Assert.False(AutomaticWan.Enabled(root));
            AutomaticWan.SetEnabled(root, true);
            Assert.True(AutomaticWan.Enabled(root));
            var target = Target(new('a', 64), new('b', 64));
            var mapped = new DirectEndpoint("8.8.4.4", 55003);
            var client = CreateClient(root, target, (route, _) =>
            {
                if (route.RelayUrl.Length == 0 || route.DirectHost.Length > 0)
                {
                    if (!reachable) throw new IOException("Mapping unreachable");
                    return Task.FromResult<Stream>(new ReplyStream(request =>
                        request.Operation == "status" && request.Token == target.Token
                            ? Reply.Success(request.Id, new { }) : Reply.Failure(request.Id, "access_denied", "")));
                }
                return Task.FromResult<Stream>(new ReplyStream(request =>
                    Reply.Success(request.Id, new { candidates = Array.Empty<DirectEndpoint>(),
                        wan = request.Args.GetProperty("automaticWan").GetBoolean() ? mapped : null })));
            });
            await client.PreferDirectAtSessionStartAsync(default);
            Assert.Equal(mapped, client.Connection.TemporaryWan);
            Assert.Equal(reachable ? mapped.Host : "", client.Connection.DirectHost);
            using var stream = await client.OpenTransportAsync(default);
            Assert.Equal(reachable ? "Direct WAN" : "Relay", client.ActiveRoute);
            string path = Path.Combine(root, "controller.connection");
            client.Save(path);
            Assert.Equal(target, RemoteClient.Load(path).Connection);
        }
        finally { Directory.Delete(root, recursive: true); }
    }

    [Fact]
    public void OccupiedComputerAndInterruptedTransportReportDifferentFailures()
    {
        Assert.Equal(UiText.DeviceInUse, MainForm.ConnectionFailureText(new RemoteOperationException("session_busy", "busy")));
        Assert.Equal(UiText.ConnectionInterruptedHeading, MainForm.ConnectionFailureText(new EndOfStreamException()));
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task MatchingSavedPrivateGrantResumesTheExistingSession(bool savedLanEndpoint)
    {
        string root = NewRoot();
        try
        {
            string fingerprint = new('a', 64), token = new('b', 64);
            var saved = Target(fingerprint, token);
            if (savedLanEndpoint) saved = saved with { DirectHost = "127.0.0.1", DirectPort = 45832 };
            SaveConnection(root, saved);
            var stream = new ReplyStream(request => Reply.Success(request.Id, new { session = new { connected = true } }));
            var calls = new List<Connection>();
            var client = CreateClient(root, Target(fingerprint), (route, _) =>
            {
                calls.Add(route);
                return Task.FromResult<Stream>(stream);
            });

            Assert.True(await client.TryResumeSavedConnectionAsync(CancellationToken.None));
            Assert.Equal(token, client.Connection.Token);
            Assert.Equal(saved.DirectHost, client.Connection.DirectHost);
            Assert.Equal(savedLanEndpoint ? "Direct LAN" : "Relay", client.ActiveRoute);
            Assert.Equal(saved with { Token = token }, calls.Single());
            var request = Assert.Single(stream.Requests);
            Assert.Equal("session.heartbeat", request.Operation);
            Assert.Equal(token, request.Token);
        }
        finally { Directory.Delete(root, recursive: true); }
    }

    [Fact]
    public async Task SavedGrantForAnotherComputerIsIgnoredWithoutOpeningTransport()
    {
        string root = NewRoot();
        try
        {
            SaveConnection(root, Target(new('b', 64), new('c', 64)) with { DirectHost = "127.0.0.1", DirectPort = 45832 });
            int opens = 0;
            var client = CreateClient(root, Target(new('a', 64)), (route, _) =>
            {
                opens++;
                throw new InvalidOperationException("A mismatched identity must not open transport.");
            });

            Assert.False(await client.TryResumeSavedConnectionAsync(CancellationToken.None));
            Assert.Equal(0, opens);
            Assert.Empty(client.Connection.Token);
        }
        finally { Directory.Delete(root, recursive: true); }
    }

    [Theory]
    [InlineData(true, false)]
    [InlineData(true, true)]
    [InlineData(false, false)]
    public async Task ConfirmedEndForgetsOnlyItsOwnSavedGrant(bool confirmed, bool replaced)
    {
        string root = NewRoot();
        try
        {
            var ending = Target(new('A', 64), new('B', 64));
            SaveConnection(root, ending);
            var stream = new ReplyStream(request =>
            {
                if (replaced) SaveConnection(root, ending with { Token = new string('C', 64) });
                return confirmed ? Reply.Success(request.Id, new { }) : Reply.Failure(request.Id, "access_denied", "Denied");
            });
            var client = CreateClient(root, ending, (_, _) => Task.FromResult<Stream>(stream));
            var end = MainForm.EndWindowsSessionAsync(client, updating: false, forgetRoot: root);
            if (confirmed) await end;
            else await Assert.ThrowsAsync<RemoteOperationException>(() => end);
            Assert.Equal(replaced || !confirmed, File.Exists(Path.Combine(root, "controller.connection")));
        }
        finally { Directory.Delete(root, recursive: true); }
    }

    [Fact]
    public async Task ConnectedCliTracksWindowsDesktopGeneration()
    {
        int generation = 3;
        var sent = new List<long>();
        var client = new RemoteClient(Target(new('a', 64), new('b', 64)), new string('c', 64),
            (_, _) => Task.FromResult<Stream>(new ReplyStream(request =>
            {
                sent.Add(request.DesktopGeneration);
                return Reply.Success(request.Id, new { machine = "TEST-PC", processId = 42, binaryMatched = true,
                    session = new { connected = true, startedUtc = "2026-09-20T12:00:00Z" }, desktopGeneration = generation, desktopReady = true });
            })));
        var remote = new ConnectedRemote(client);
        var status = await ConnectedCli.ExecuteAsync(Json.Element(new { operation = "status" }), () => remote, default);
        Assert.True(status.Ok);
        generation++;
        var shot = await ConnectedCli.ExecuteAsync(Json.Element(new { operation = "screenshot", targetId = status.TargetId }), () => remote, default);
        Assert.False(shot.Ok);
        Assert.Equal("target_changed", shot.Error);
        Assert.Equal(new long[] { 0, 3, 3 }, sent);
        // A new desktop requires a fresh status even if the network connection survived.
        var current = await ConnectedCli.ExecuteAsync(Json.Element(new { operation = "status" }), () => remote, default);
        Assert.True(current.Ok);
        Assert.NotEqual(status.TargetId, current.TargetId);
        shot = await ConnectedCli.ExecuteAsync(Json.Element(new { operation = "screenshot", targetId = current.TargetId }), () => remote, default);
        Assert.True(shot.Ok, shot.Message);
        Assert.Equal(new long[] { 0, 3, 3, 4, 4, 4, 4 }, sent);
    }

    [Fact]
    public async Task ConnectedCliKeepsHeartbeatsOnOwner()
    {
        int opens = 0, calls = 0;
        var client = new RemoteClient(Target(new('a', 64), new('b', 64)), new string('c', 64), (_, _) =>
        {
            opens++;
            bool forwarded = false;
            return Task.FromResult<Stream>(new ReplyStream(request =>
            {
                calls++;
                if (forwarded && request.Operation == "session.heartbeat")
                    return Reply.Failure(request.Id, "session_changed", "Windows changed desktops.");
                forwarded |= request.Operation == "status";
                return Reply.Success(request.Id, new { machine = "TEST-PC", processId = 42, binaryMatched = true,
                    session = new { connected = true, startedUtc = "2026-09-20T12:00:00Z" },
                    desktopGeneration = 3, desktopReady = true, signedOut = true }) with { KeepAlive = true };
            }));
        });
        var remote = new ConnectedRemote(client);
        for (int i = 0; i < 3; i++)
        {
            var status = await ConnectedCli.ExecuteAsync(Json.Element(new { operation = "status" }), () => remote, default);
            Assert.True(status.Ok, status.Message);
        }
        await client.CloseHeartbeatChannelAsync();
        Assert.Equal(2, opens);
        Assert.Equal(6, calls);
    }

    [Fact]
    public async Task SuccessfulLanPairingClearsTheEarlierResumeRouteFailure()
    {
        var target = Target(new('a', 64), new('b', 64)) with { DirectHost = "127.0.0.1", DirectPort = 45832 };
        bool directWorks = false;
        var attempts = new List<string>();
        var client = new RemoteClient(target, (route, _) =>
        {
            attempts.Add(route.DirectHost.Length > 0 ? "direct" : "relay");
            if (route.DirectHost.Length > 0 && !directWorks) throw new IOException("Earlier resume failed.");
            return Task.FromResult<Stream>(new ReplyStream(request => Reply.Success(request.Id, new { })));
        });
        Assert.True((await client.CallAsync("status")).Ok);
        Assert.Equal("Relay", client.ActiveRoute);

        directWorks = true;
        client.SetPairedConnection(target with { Token = new('c', 64) });
        Assert.True((await client.CallAsync("status")).Ok);
        Assert.Equal(new[] { "direct", "relay", "direct" }, attempts);
        Assert.Equal("Direct LAN", client.ActiveRoute);
    }

    [Theory]
    [InlineData(true, true)]
    [InlineData(false, true)]
    [InlineData(false, false)]
    public async Task FirstScreenRetriesLanAfterSavedSessionHeartbeatFallsBack(bool lanRecovers, bool economyEnabled)
    {
        var endpoint = new DirectEndpoint("127.0.0.1", 45832);
        var target = Target(new('a', 64), new('b', 64)) with { DirectHost = endpoint.Host, DirectPort = endpoint.Port };
        bool directWorks = false;
        int directAttempts = 0;
        var requests = new List<(string Route, Request Request)>();
        var client = new RemoteClient(target, (route, _) =>
        {
            bool direct = route.DirectHost.Length > 0 || route.RelayUrl.Length == 0;
            if (direct)
            {
                directAttempts++;
                if (!directWorks) throw new IOException("LAN listener is still starting.");
            }
            return Task.FromResult<Stream>(new ReplyStream(request =>
            {
                requests.Add((direct ? "Direct LAN" : "Relay", request));
                if (request.Operation == "connection.candidates")
                    return Reply.Success(request.Id, new { candidates = new[] { endpoint } });
                if (request.Operation == "screen.stream")
                    return Reply.Failure(request.Id, "test_stream_finished", "Route selected; no frames needed.");
                return Reply.Success(request.Id, new { session = new { connected = true } });
            }));
        });

        Assert.True((await client.HeartbeatAsync()).GetProperty("session").GetProperty("connected").GetBoolean());
        Assert.Equal("Relay", client.ActiveRoute);
        directWorks = lanRecovers;
        await client.PreferDirectAtSessionStartAsync(CancellationToken.None);
        Assert.Equal(lanRecovers ? endpoint.Host : "", client.Connection.DirectHost);
        await Assert.ThrowsAsync<RemoteOperationException>(() => client.StreamAdaptiveAsync(_ => Task.CompletedTask, null,
            seconds: StreamPolicy.LiveStreamSeconds, relayEconomy: economyEnabled));
        Assert.Equal(lanRecovers ? "Direct LAN" : "Relay", client.ScreenRoute);
        Assert.Equal(lanRecovers ? 3 : 2, directAttempts);
        var screen = Assert.Single(requests, item => item.Request.Operation == "screen.stream");
        Assert.Equal(client.ScreenRoute, screen.Route);
        Assert.Equal(target.Token, screen.Request.Token);
        bool economy = economyEnabled && !lanRecovers;
        Assert.True(screen.Request.Args.GetProperty("streamIdle").GetBoolean());
        Assert.Equal(economy ? 0 : 60, screen.Request.Args.Int("interactiveFps"));
        Assert.Equal(!economy, screen.Request.Args.GetProperty("jpegRegions").GetBoolean());
        Assert.Equal(StreamPolicy.LiveStreamSeconds, screen.Request.TimeoutSeconds);
        Assert.Equal(economy, screen.Request.Args.GetProperty("relayEconomy").GetBoolean());
        Assert.Equal(economy ? 3 : 30, screen.Request.Args.Int("fps"));
        Assert.Equal(economy ? 1280 : 1920, screen.Request.Args.Int("maxWidth"));
        Assert.Equal(economy ? 55 : 65, screen.Request.Args.Int("quality"));
        if (lanRecovers) Assert.Equal(target.Token, Assert.Single(requests, item => item.Request.Operation == "status").Request.Token);
    }

    [Fact]
    public async Task DirectWanDesktopRequestsInteractiveVideoEvenWithRelayEconomyEnabled()
    {
        var target = Target(new('a', 64), new('b', 64)) with { WanEndpoint = new("203.0.113.1", 45832) };
        var client = new RemoteClient(target, (route, _) => Task.FromResult<Stream>(new ReplyStream(request =>
        {
            Assert.Equal(target.WanEndpoint.Host, route.DirectHost);
            Assert.Equal(60, request.Args.Int("interactiveFps"));
            Assert.True(request.Args.GetProperty("jpegRegions").GetBoolean());
            Assert.True(request.Args.GetProperty("streamIdle").GetBoolean());
            return Reply.Failure(request.Id, "test_stream_finished", "Route selected.");
        })));
        await Assert.ThrowsAsync<RemoteOperationException>(() => client.StreamAdaptiveAsync(_ => Task.CompletedTask, null, relayEconomy: true));
        Assert.Equal("Direct WAN", client.ScreenRoute);
    }

    [Fact]
    public async Task PostUpdateHeartbeatRestoresLanWhenTheListenerReturnsAfterRelayViewingStarts()
    {
        var endpoint = new DirectEndpoint("127.0.0.1", 45832);
        var target = Target(new('a', 64), new('b', 64)) with { DirectHost = endpoint.Host, DirectPort = endpoint.Port };
        bool lanReady = false;
        var requests = new List<(bool Direct, Request Request)>();
        var client = new RemoteClient(target, (route, _) =>
        {
            bool direct = route.DirectHost.Length > 0 || route.RelayUrl.Length == 0;
            if (direct && !lanReady) throw new IOException("LAN listener is still starting after the update.");
            return Task.FromResult<Stream>(new ReplyStream(request =>
            {
                requests.Add((direct, request));
                return request.Operation switch
                {
                    "connection.candidates" => Reply.Success(request.Id, new { candidates = new[] { endpoint } }),
                    "screen.stream" => Reply.Failure(request.Id, "test_stream_finished", "Route selected."),
                    _ => Reply.Success(request.Id, new { persistent = true, session = new { connected = true } })
                };
            }));
        }) { RestoringLanAfterUpdate = true };

        try
        {
            await client.HeartbeatAsync();
            string relayHeartbeat = client.HeartbeatTransportId;
            Assert.NotEmpty(relayHeartbeat);
            await Assert.ThrowsAsync<RemoteOperationException>(() => client.StreamAdaptiveAsync(_ => Task.CompletedTask, null));
            Assert.Equal("Relay", client.ScreenRoute);
            Assert.Empty(client.Connection.DirectHost);

            lanReady = true;
            client.SignInDesktopInput = true;
            await client.HeartbeatAsync();
            Assert.Equal(relayHeartbeat, client.HeartbeatTransportId);
            Assert.Empty(client.Connection.DirectHost);

            client.SignInDesktopInput = false;
            await client.HeartbeatAsync();
            Assert.NotEmpty(client.HeartbeatTransportId);
            Assert.NotEqual(relayHeartbeat, client.HeartbeatTransportId);
            Assert.Equal("Direct LAN", client.ActiveRoute);
            Assert.Equal(endpoint.Host, client.Connection.DirectHost);
            await Assert.ThrowsAsync<RemoteOperationException>(() => client.StreamAdaptiveAsync(_ => Task.CompletedTask, null));
            Assert.Equal("Direct LAN", client.ScreenRoute);
            Assert.Equal(new[] { false, true }, requests.Where(x => x.Request.Operation == "screen.stream").Select(x => x.Direct));
            Assert.All(requests, item => Assert.Equal(target.Token, item.Request.Token));
        }
        finally { await client.CloseHeartbeatChannelAsync(); }
    }

    [Theory]
    [InlineData("", false)]
    [InlineData("android", false)]
    [InlineData("android", true)]
    public async Task ExpiredSavedGrantFallsBackWithoutRetryingRotatedPhoneInvitations(string platform, bool rotated)
    {
        string root = NewRoot();
        try
        {
            string fingerprint = new('a', 64), token = new('b', 64);
            var target = Target(fingerprint) with { Platform = platform };
            SaveConnection(root, target with { Token = token });
            var stream = new ReplyStream(request => Reply.Failure(request.Id, "access_denied", "The support session has ended."));
            if (rotated) target = target with { Host = "RD-FEDC-BA98-7654-3210" };
            var client = CreateClient(root, target, (_, _) => Task.FromResult<Stream>(stream));

            Assert.False(await client.TryResumeSavedConnectionAsync(CancellationToken.None));
            Assert.Empty(client.Connection.Token);
            if (rotated) Assert.Empty(stream.Requests);
            else Assert.Equal(token, Assert.Single(stream.Requests).Token);
        }
        finally { Directory.Delete(root, recursive: true); }
    }

    [Theory]
    [InlineData("cancel")]
    [InlineData("transport")]
    [InlineData("auth")]
    public async Task ResumeFailuresPropagateAndRestoreTheOriginalConnection(string failure)
    {
        string root = NewRoot();
        try
        {
            string fingerprint = new('a', 64), token = new('b', 64);
            SaveConnection(root, Target(fingerprint, token));
            int opens = 0;
            var client = CreateClient(root, Target(fingerprint), (route, ct) =>
            {
                opens++;
                if (failure == "cancel") return Task.FromCanceled<Stream>(ct);
                if (failure == "transport") throw new IOException("scripted transport failure");
                return Task.FromResult<Stream>(new ReplyStream(request => Reply.Failure(request.Id, "authentication_failed", "scripted authentication failure.")));
            });
            using var cancellation = new CancellationTokenSource();
            if (failure == "cancel") cancellation.Cancel();

            if (failure == "cancel")
                await Assert.ThrowsAnyAsync<OperationCanceledException>(() => client.TryResumeSavedConnectionAsync(cancellation.Token));
            else if (failure == "transport")
                await Assert.ThrowsAsync<IOException>(() => client.TryResumeSavedConnectionAsync(CancellationToken.None));
            else
                await Assert.ThrowsAsync<RemoteOperationException>(() => client.TryResumeSavedConnectionAsync(CancellationToken.None));

            Assert.Equal(1, opens);
            Assert.Empty(client.Connection.Token);
        }
        finally { Directory.Delete(root, recursive: true); }
    }

    private static RemoteClient CreateClient(string root, Connection target, Func<Connection, CancellationToken, Task<Stream>> factory) =>
        new(target, factory) { AdminRoot = root };

    private static Connection Target(string fingerprint, string token = "") =>
        new("RD-0123-4567-89AB-CDEF", 443, fingerprint, token, RelayUrl: "https://relay.example");

    private static string NewRoot()
    {
        string root = Path.Combine(Path.GetTempPath(), "RemoteDebugger-Resume-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        return root;
    }

    private static void SaveConnection(string root, Connection connection) =>
        Vault.Save(Path.Combine(root, "controller.connection"), JsonSerializer.SerializeToUtf8Bytes(connection, Json.Options));

    private sealed class ReplyStream(Func<Request, Reply> replyFactory) : Stream
    {
        private readonly List<byte> pending = [];
        private readonly List<byte> incoming = [];
        public List<Request> Requests { get; } = [];
        public override bool CanRead => true;
        public override bool CanSeek => false;
        public override bool CanWrite => true;
        public override long Length => throw new NotSupportedException();
        public override long Position { get => throw new NotSupportedException(); set => throw new NotSupportedException(); }
        public override void Flush() { }
        public override Task FlushAsync(CancellationToken cancellationToken) => Task.CompletedTask;
        public override int Read(byte[] buffer, int offset, int count) => ReadAsync(buffer.AsMemory(offset, count)).AsTask().GetAwaiter().GetResult();
        public override ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken cancellationToken = default)
        {
            int count = Math.Min(buffer.Length, incoming.Count);
            if (count == 0) return ValueTask.FromResult(0);
            incoming.Take(count).ToArray().CopyTo(buffer);
            incoming.RemoveRange(0, count);
            return ValueTask.FromResult(count);
        }
        public override void SetLength(long value) => throw new NotSupportedException();
        public override long Seek(long offset, SeekOrigin origin) => throw new NotSupportedException();
        public override void Write(byte[] buffer, int offset, int count) => WriteAsync(buffer.AsMemory(offset, count)).AsTask().GetAwaiter().GetResult();
        public override ValueTask WriteAsync(ReadOnlyMemory<byte> buffer, CancellationToken cancellationToken = default)
        {
            pending.AddRange(buffer.ToArray());
            while (pending.Count >= 4)
            {
                int size = BinaryPrimitives.ReadInt32BigEndian(pending.Take(4).ToArray());
                if (size < 1 || pending.Count < size + 4) break;
                byte[] body = pending.Skip(4).Take(size).ToArray();
                pending.RemoveRange(0, size + 4);
                var request = JsonSerializer.Deserialize<Request>(body, Json.Options) ?? throw new InvalidDataException("Missing scripted request.");
                Requests.Add(request);
                QueueReply(replyFactory(request));
            }
            return ValueTask.CompletedTask;
        }
        private void QueueReply(Reply reply)
        {
            byte[] body = JsonSerializer.SerializeToUtf8Bytes(reply, Json.Options);
            byte[] frame = new byte[4 + body.Length];
            BinaryPrimitives.WriteInt32BigEndian(frame, body.Length);
            body.CopyTo(frame, 4);
            incoming.AddRange(frame);
        }
    }
}
