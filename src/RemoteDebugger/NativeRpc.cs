#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativeRpc
{
    private unsafe delegate int Frame(byte* input, int length, byte* output);
    private unsafe delegate int Match(char* expected, char* actual, int length, int got, int keep);
    private static readonly Frame Format = NativeFrames.Export<Frame>("rd_rpc_frame");
    private static readonly Match Check = NativeFrames.Export<Match>("rd_rpc_reply");

    private static unsafe int FrameSize(byte[] input, byte[]? output)
    {
        fixed (byte* src = input, dst = output)
        {
            int n = Format(src, input.Length, dst);
            return n > 0 ? n : throw new InvalidDataException("Invalid frame length.");
        }
    }

    public static async Task WriteAsync<T>(Stream stream, T value, CancellationToken ct)
    {
        byte[] body = JsonSerializer.SerializeToUtf8Bytes(value, Json.Options);
        if (body.Length > Wire.MaxFrame) throw new InvalidDataException("Frame exceeds 4 MiB.");
        byte[] frame = new byte[4 + body.Length];
        FrameSize(body, frame);
        await stream.WriteAsync(frame, ct).ConfigureAwait(false);
        await stream.FlushAsync(ct).ConfigureAwait(false);
    }

    public static async Task<T> ReadAsync<T>(Stream stream, CancellationToken ct)
    {
        byte[] header = new byte[4];
        await stream.ReadExactlyAsync(header, ct).ConfigureAwait(false);
        byte[] body = new byte[FrameSize(header, null)];
        await stream.ReadExactlyAsync(body, ct).ConfigureAwait(false);
        return JsonSerializer.Deserialize<T>(body, Json.Options) ?? throw new InvalidDataException("Empty message.");
    }

    internal static unsafe bool Validate(string id, Reply reply)
    {
        fixed (char* expected = id, actual = reply.Id)
        {
            int result = Check(expected, actual, id.Length, reply.Id?.Length ?? -1, reply.KeepAlive ? 1 : 0);
            if (result < 0) throw new InvalidDataException("Reply did not match its request.");
            return result == 1;
        }
    }
}

// Rust tracks idle order, lease deadlines and invalidation. The slots keep
// Stream references in the CLR and are moved under the same lock as the pool.
internal sealed class NativeRpcPool(Func<CancellationToken, Task<Stream>> connect, int capacity = 4)
{
    [StructLayout(LayoutKind.Sequential)]
    private unsafe struct Pool
    {
        internal ulong Generation;
        private fixed ulong deadlines[4];
        private fixed uint order[4];
        internal uint Count;
    }
    private delegate int Lease(ref Pool pool, int op, ulong now, ulong epoch, uint info);
    private static readonly Lease Move = NativeFrames.Export<Lease>("rd_rpc_lease");
    private sealed record Idle(Stream Stream, object? Key);
    private readonly Idle?[] slots = new Idle?[4];
    private System.Threading.Timer? idleTimeout;
    private Pool pool;

    public async Task<Reply> CallAsync(Request request, CancellationToken ct, object? key = null)
    {
        Stream? stream = null;
        ulong epoch;
        while (true)
        {
            Idle cached;
            lock (slots)
            {
                epoch = pool.Generation;
                uint matches = 0;
                for (int i = 0; i < slots.Length; ++i)
                    if (slots[i] is { } item && Equals(item.Key, key)) matches |= 1u << i;
                int next = Move(ref pool, 0, (ulong)Environment.TickCount64, epoch, matches);
                if (pool.Count == 0) idleTimeout?.Change(Timeout.Infinite, Timeout.Infinite);
                if (next == -1) break;
                if (next is < 0 or >= 8) throw new InvalidOperationException("Invalid RPC lease.");
                cached = slots[next % 4] ?? throw new InvalidOperationException("Missing RPC stream.");
                slots[next % 4] = null;
                if (next < 4) { stream = cached.Stream; break; }
            }
            await cached.Stream.DisposeAsync().ConfigureAwait(false);
        }

        stream ??= await connect(ct).ConfigureAwait(false);
        bool reuse = false;
        try
        {
            await NativeRpc.WriteAsync(stream, request with { KeepAlive = true }, ct).ConfigureAwait(false);
            var reply = await NativeRpc.ReadAsync<Reply>(stream, ct).ConfigureAwait(false);
            reuse = NativeRpc.Validate(request.Id, reply);
            return reply;
        }
        finally
        {
            if (reuse)
            {
                lock (slots)
                {
                    int slot = Move(ref pool, 1, (ulong)Environment.TickCount64, epoch, (uint)capacity);
                    if (slot >= 0)
                    {
                        slots[slot] = new(stream, key);
                        stream = null;
                        idleTimeout ??= new System.Threading.Timer(state => { _ = ClearAsync(); });
                        idleTimeout.Change(TimeSpan.FromSeconds(20), Timeout.InfiniteTimeSpan);
                    }
                }
            }
            if (stream != null) await stream.DisposeAsync().ConfigureAwait(false);
        }
    }

    public async Task ClearAsync()
    {
        Idle?[] cached;
        lock (slots)
        {
            Move(ref pool, 2, 0, 0, 0);
            cached = (Idle?[])slots.Clone();
            Array.Clear(slots);
            idleTimeout?.Dispose();
            idleTimeout = null;
        }
        foreach (var item in cached)
            if (item != null) await item.Stream.DisposeAsync().ConfigureAwait(false);
    }
}
#endif
