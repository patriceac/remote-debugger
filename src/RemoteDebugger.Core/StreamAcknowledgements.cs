using System.Text.Json;

namespace RemoteDebugger.Core;

/// <summary>Bound outstanding frames while the viewer acknowledges them in order.</summary>
public sealed class StreamAcknowledgements(Stream stream, CancellationToken ct, Action activity, bool interactive = false,
    long captureGeneration = 0) : IAsyncDisposable
{
    public const long NoSample = -2; // Local service pipe only. No viewer sequence is consumed.
    private readonly CancellationTokenSource lifetime = CancellationTokenSource.CreateLinkedTokenSource(ct);
    private readonly Queue<long> sequences = new();
    private Task<JsonElement>? pending;

    public async Task AddAsync(long sequence)
    {
        sequences.Enqueue(sequence);
        pending ??= ReadAsync();
        // A 50 ms relay round trip can span three repaints during a 60 Hz input burst.
        if (sequences.Count >= (interactive ? 4 : 2)) await CompleteAsync();
    }

    public async Task ObserveAsync()
    {
        if (pending?.IsCompleted == true) await CompleteAsync();
    }

    public async Task DrainAsync()
    {
        while (pending != null) await CompleteAsync();
    }

    private async Task CompleteAsync()
    {
        var ack = await pending!;
        long sequence = sequences.Dequeue();
        if (ack.Long("sequence", long.MinValue) != sequence ||
            captureGeneration > 0 && sequence != -1 && ack.Long("capture") != captureGeneration)
            throw new InvalidDataException("Invalid stream acknowledgement.");
        if (sequence != NoSample) activity();
        pending = sequences.Count == 0 ? null : ReadAsync();
    }

    private async Task<JsonElement> ReadAsync()
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
        timeout.CancelAfter(TimeSpan.FromSeconds(5));
        return await Wire.ReadAsync<JsonElement>(stream, timeout.Token);
    }

    public async ValueTask DisposeAsync()
    {
        lifetime.Cancel();
        if (pending != null) { try { await pending; } catch { } }
        lifetime.Dispose();
    }
}
