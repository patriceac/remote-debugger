using RemoteDebugger.Core;
using Xunit;

public sealed class StreamAcknowledgementsTests
{
    [Theory]
    [InlineData(false, 2)]
    [InlineData(true, 4)]
    public async Task BoundsOutstandingFramesAndDrainsInOrder(bool interactive, int limit)
    {
        using var stream = new GatedStream();
        for (int sequence = 0; sequence < limit; sequence++)
            await Wire.WriteAsync(stream, new { sequence }, default);
        stream.Position = 0;
        int observed = 0;
        await using var acks = new StreamAcknowledgements(stream, default, () => observed++, interactive);
        for (int sequence = 0; sequence < limit - 1; sequence++)
            await acks.AddAsync(sequence).WaitAsync(TimeSpan.FromSeconds(2));
        var last = acks.AddAsync(limit - 1);
        Assert.False(last.IsCompleted);
        stream.Ready.SetResult();
        await last; await acks.DrainAsync();
        Assert.Equal(limit, observed);
    }

    private sealed class GatedStream : MemoryStream
    {
        public TaskCompletionSource Ready { get; } = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public override async ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken ct = default)
        { await Ready.Task.WaitAsync(ct); return await base.ReadAsync(buffer, ct); }
    }
}
