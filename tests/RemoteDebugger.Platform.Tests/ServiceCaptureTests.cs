using System.Text.Json;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

public sealed class ServiceCaptureTests
{
    [Theory]
    [InlineData("stream_failed", false)]
    [InlineData("desktop_ending", true)]
    public async Task OnlyAnEndingDesktopRetiresBeforeConsentPipeClosure(string error, bool ending)
    {
        using var packets = new MemoryStream();
        var message = JsonSerializer.SerializeToUtf8Bytes(new { type = "stream_error", error });
        await Wire.WriteStreamPacketAsync(packets, new(StreamPacketKind.Control, -1, DateTimeOffset.UtcNow, 0, message), default);
        using var desktop = new Duplex(packets);
        using var viewer = new MemoryStream();
        await using var acks = new StreamAcknowledgements(viewer, default, () => { });
        bool retired = false;
        Assert.Equal(8L, await DesktopStreamSender.ForwardFramesAsync(viewer, desktop, acks, default, default, 8, 42,
            () => true, () => retired = true));
        Assert.Equal(ending, retired);
        Assert.Equal(0L, viewer.Length);
    }

    [Fact]
    public void FirstTransitionTimingSeparatesSourcePipeAndCaptureAcrossRetries()
    {
        var timing = new AgentServer.TransitionTiming();
        timing.Begin(100);
        timing.Mark("initial_pipe", 120);
        timing.Mark("initial_capture", 135);
        timing.Mark("blank_surface", 185);
        timing.Begin(100);
        timing.Mark("initial_capture", 195);
        timing.Mark("ending_live", 215);
        var waits = timing.Snapshot()!.WaitMs!;
        Assert.Equal(20, waits["initial_source"]);
        Assert.Equal(15, waits["initial_pipe"]);
        Assert.Equal(70, waits["initial_capture"]);
        Assert.Equal(10, waits["blank_surface"]);
    }

    [Theory]
    [InlineData("welcome", true)]
    [InlineData("signing_out", true)]
    [InlineData("desktop", false)]
    [InlineData("", false)]
    public void OnlyVerifiedWindowsProgressSurvivesItsSourceWithinOneHandoff(string progress, bool hold)
    {
        var window = new object();
        var preview = new RemoteClient.WindowsPreview(window, progress);
        Assert.True(preview.Visible(window, true, 99));
        Assert.Equal(hold, preview.Visible(window, false, 100));
        Assert.Equal(hold, preview.Visible(window, false, 3544));
        Assert.False(preview.Visible(new object(), true, 5));
        Assert.False(preview.Visible(null, false, 5));
        Assert.False(preview.Visible(window, true, 6000));
    }

    [Fact]
    public void SlowSamplingKeepsTheReaderButNeverPublishesAStaleImage()
    {
        Assert.True(AgentServer.FreshSample(1000, 1240));
        Assert.False(AgentServer.FreshSample(1000, 1500));
        Assert.False(AgentServer.FreshSample(1000, 999));
    }

    [Fact]
    public void InputDesktopCheckRequiresTheBoundDesktopAndItsName()
    {
        Assert.False(DesktopCapture.OnInputDesktop("invalid-desktop"));
        if (!DesktopCapture.UserDesktopIsActive) return;
        Assert.True(DesktopCapture.OnInputDesktop("Default"));
        Assert.False(DesktopCapture.OnSignInDesktop);
    }

    [Fact]
    public void ClosingAnIdlePipeCannotReleaseTheNextCapture()
    {
        var gate = new AgentServer.TransitionGate();
        var message = Json.Element(new { transition = "A", session = 2, lost = 4488 });
        var old = new AgentServer.TransitionRead(message);
        var next = new AgentServer.TransitionRead(message);
        Assert.Null(gate.Begin(old, 0));
        old.Stage = "copy";
        Assert.Equal("copy", gate.Begin(next, 15));
        Assert.True(gate.End(old)); // JPEG complete, waiting on the pipe
        Assert.Null(gate.Begin(next, 32));
        Assert.False(gate.End(old)); // previous pipe closed
        Assert.Equal("desktop", gate.Begin(old, 48));
        Assert.True(gate.End(next));
        Assert.Null(gate.Begin(old, 64));
    }

    [Fact]
    public void OneTimedOutPullCanBeReplacedOnlyWithinTheSameTransition()
    {
        var gate = new AgentServer.TransitionGate();
        static AgentServer.TransitionRead Pull(int session = 2) =>
            new(Json.Element(new { transition = "A", session, lost = 4488 }));
        var old = Pull();
        var fresh = Pull();
        Assert.Null(gate.Begin(old, 0));
        old.Stage = "postcheck";
        Assert.Equal("postcheck", gate.Begin(fresh, AgentServer.TransitionTimeoutMs - 1));
        Assert.Equal("postcheck", gate.Begin(Pull(3), AgentServer.TransitionTimeoutMs));
        Assert.Null(gate.Begin(fresh, AgentServer.TransitionTimeoutMs));
        Assert.Equal("desktop", gate.Begin(Pull(), AgentServer.TransitionTimeoutMs * 2)); // never a third concurrent read
        Assert.True(gate.End(fresh));
        Assert.Null(gate.Begin(fresh, AgentServer.TransitionTimeoutMs * 2 + 10));
        Assert.False(gate.End(old)); // no late image
        Assert.True(gate.End(fresh));
        var later = Pull(3);
        Assert.Null(gate.Begin(later, AgentServer.TransitionTimeoutMs * 2 + 100));
        Assert.True(gate.End(later));
    }

    [Fact]
    public void CaptureThreadCannotMoveToAnotherWindowsTransition()
    {
        JsonElement Pull(string transition = "A", int session = 2, long lost = 4488, bool fromSignIn = false) =>
            Json.Element(new { transition, session, lost, fromSignIn });
        Assert.True(AgentServer.SameTransition(Pull(), Pull()));
        Assert.False(AgentServer.SameTransition(Pull(), Pull(transition: "B")));
        Assert.False(AgentServer.SameTransition(Pull(), Pull(session: 3)));
        Assert.False(AgentServer.SameTransition(Pull(), Pull(lost: 4490)));
        Assert.False(AgentServer.SameTransition(Pull(), Pull(fromSignIn: true)));
    }

    private sealed class Duplex(MemoryStream input) : MemoryStream(input.ToArray())
    {
        internal readonly MemoryStream Output = new();
        public override ValueTask WriteAsync(ReadOnlyMemory<byte> buffer, CancellationToken ct = default) =>
            Output.WriteAsync(buffer, ct);
    }

    [Fact]
    public async Task CancellingPausedVideoStopsAfterAnIdleNoticeWithoutSendingPixels()
    {
        using var lifetime = new CancellationTokenSource();
        using var replies = new MemoryStream();
        await Wire.WriteAsync(replies, new { sequence = -1 }, default);
        using var viewer = new Duplex(replies);
        await using var acks = new StreamAcknowledgements(viewer, lifetime.Token, lifetime.Cancel);
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() =>
            new DesktopStreamSender().WaitForUserDesktopAsync(viewer, acks, () => false, lifetime.Token));
        viewer.Output.Position = 0;
        var packet = await Wire.ReadStreamPacketAsync(viewer.Output, default);
        Assert.Equal(StreamPacketKind.Control, packet.Kind);
        Assert.Equal("stream_idle", JsonSerializer.Deserialize<JsonElement>(packet.Payload).Str("type"));
        Assert.Equal(viewer.Output.Length, viewer.Output.Position);
    }

    [Fact]
    public async Task GeometryCanPrecedeTheFirstFrameButStillNeedsAnExplicitAcknowledgement()
    {
        using var replies = new MemoryStream();
        await Wire.WriteAsync(replies, new { sequence = -1 }, default);
        await Wire.WriteAsync(replies, new { sequence = 8 }, default);
        await Wire.WriteAsync(replies, new { }, default);
        using var viewer = new Duplex(replies);
        int observed = 0;
        await using var acks = new StreamAcknowledgements(viewer, default, () => observed++, interactive: true);
        var sender = new DesktopStreamSender();
        await sender.SendStreamControlAsync(viewer, acks, new { type = "stream_geometry" }, default, frameFollows: true);
        Assert.Equal(0, observed);
        await acks.AddAsync(8);
        await acks.DrainAsync();
        Assert.Equal(2, observed);
        await Assert.ThrowsAsync<InvalidDataException>(() =>
            sender.SendStreamControlAsync(viewer, acks, new { type = "desktop_switching" }, default));
    }

    [Fact]
    public async Task OnlySamplesReceiveCaptureCreditsAndEmptySamplesStayLocal()
    {
        using var packets = new MemoryStream();
        await Wire.WriteStreamPacketAsync(packets, new(StreamPacketKind.Jpeg, 0, DateTimeOffset.UtcNow, 0, [1]), default);
        await Wire.WriteStreamPacketAsync(packets, new(StreamPacketKind.Control, -1, DateTimeOffset.UtcNow, 0,
            """{"type":"codec_changed"}"""u8.ToArray()), default);
        await Wire.WriteStreamPacketAsync(packets, new(StreamPacketKind.Control, -2, DateTimeOffset.UtcNow, 0, []), default);
        using var replies = new MemoryStream();
        await Wire.WriteAsync(replies, new { sequence = 8 }, default);
        await Wire.WriteAsync(replies, new { sequence = -1 }, default);
        using var desktop = new Duplex(packets);
        using var viewer = new Duplex(replies);
        await using var acks = new StreamAcknowledgements(viewer, default, () => { });
        Assert.Equal(9L, await DesktopStreamSender.ForwardFramesAsync(viewer, desktop, acks, default, default, 8, 42));
        await acks.DrainAsync();
        viewer.Output.Position = desktop.Output.Position = 0;
        Assert.Equal(8L, (await Wire.ReadStreamPacketAsync(viewer.Output, default)).Sequence);
        Assert.Equal(-1L, (await Wire.ReadStreamPacketAsync(viewer.Output, default)).Sequence);
        Assert.Equal(viewer.Output.Length, viewer.Output.Position);
        foreach (long sequence in new long[] { 0, -1, -2 })
        {
            var ack = await Wire.ReadAsync<JsonElement>(desktop.Output, default);
            Assert.Equal(sequence, ack.Long("sequence"));
            Assert.Equal(sequence == -1 ? 0L : 42L, ack.Long("capture"));
        }
    }

    [Theory]
    [InlineData(0)]
    [InlineData(-2)]
    public async Task StaleGenerationCannotAuthorizeAnotherSample(long sequence)
    {
        using var pipe = new MemoryStream();
        await Wire.WriteAsync(pipe, new { sequence, capture = 41 }, default);
        pipe.Position = 0;
        await using var acks = new StreamAcknowledgements(pipe, default, () => { }, captureGeneration: 42);
        await acks.AddAsync(sequence);
        await Assert.ThrowsAsync<InvalidDataException>(acks.DrainAsync);
    }

    [Fact]
    public async Task RetiredSourceCannotForwardOrReceiveCredit()
    {
        using var packets = new MemoryStream();
        await Wire.WriteStreamPacketAsync(packets, new(StreamPacketKind.Jpeg, 0, DateTimeOffset.UtcNow, 0, [1]), default);
        using var desktop = new Duplex(packets);
        using var viewer = new MemoryStream();
        await using var acks = new StreamAcknowledgements(viewer, default, () => { });
        Assert.Equal(8L, await DesktopStreamSender.ForwardFramesAsync(viewer, desktop, acks, default, default, 8, 42, () => false));
        Assert.Equal(0L, viewer.Length);
        Assert.Equal(0L, desktop.Output.Length);
    }
}
