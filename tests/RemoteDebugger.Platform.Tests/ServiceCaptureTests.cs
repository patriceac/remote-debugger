using System.Text.Json;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

public sealed class ServiceCaptureTests
{
    [Fact]
    public void ClosingAnIdlePipeCannotReleaseTheNextCapture()
    {
        AgentServer.TransitionRead? active = null;
        var old = new AgentServer.TransitionRead();
        var next = new AgentServer.TransitionRead();
        Assert.Null(old.Begin(ref active));
        old.Stage = "copy";
        Assert.Equal("copy", next.Begin(ref active));
        old.End(ref active); // JPEG complete, waiting on the pipe
        Assert.Null(next.Begin(ref active));
        old.End(ref active); // previous pipe closed
        Assert.Equal("desktop", old.Begin(ref active));
        next.End(ref active);
        Assert.Null(old.Begin(ref active));
    }

    [Fact]
    public void CaptureThreadCannotMoveToAnotherWindowsTransition()
    {
        JsonElement Pull(string transition = "A", int session = 2, long lost = 4488) =>
            Json.Element(new { transition, session, lost });
        Assert.True(AgentServer.SameTransition(Pull(), Pull()));
        Assert.False(AgentServer.SameTransition(Pull(), Pull(transition: "B")));
        Assert.False(AgentServer.SameTransition(Pull(), Pull(session: 3)));
        Assert.False(AgentServer.SameTransition(Pull(), Pull(lost: 4490)));
    }

    private sealed class Duplex(MemoryStream input) : MemoryStream(input.ToArray())
    {
        internal readonly MemoryStream Output = new();
        public override ValueTask WriteAsync(ReadOnlyMemory<byte> buffer, CancellationToken ct = default) =>
            Output.WriteAsync(buffer, ct);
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
