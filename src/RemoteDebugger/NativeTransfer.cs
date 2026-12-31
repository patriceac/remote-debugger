#if RD_NATIVE_DESKTOP
using System.Buffers;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The signed module owns the reusable payload, chunk boundaries, digest and
// acknowledgement order. Only the authenticated host touches files or sockets.
internal static class NativeTransfer
{
    [StructLayout(LayoutKind.Sequential)]
    private struct Cursor { private long at, end, acknowledged, total; }
    private delegate int Start(out Cursor cursor, long offset, long total);
    private delegate int Next(ref Cursor cursor, out long boundary);
    private delegate int Ack(ref Cursor cursor, long offset, [Out] byte[] frame);
    private delegate nint Allocate(out nint data, out int size);
    private delegate void Free(nint handle);
    private delegate int Digest(nint handle, int count, [Out] byte[] result);
    private delegate int Chunk(long offset, int count, long written, long size);
    private static readonly Start Open = NativeFrames.Export<Start>("rd_transfer_start");
    private static readonly Next Take = NativeFrames.Export<Next>("rd_transfer_next");
    private static readonly Ack Confirm = NativeFrames.Export<Ack>("rd_transfer_ack");
    private static readonly Allocate Create = NativeFrames.Export<Allocate>("rd_transfer_buffer");
    private static readonly Free Close = NativeFrames.Export<Free>("rd_transfer_close");
    private static readonly Digest Hash = NativeFrames.Export<Digest>("rd_transfer_hash");
    private static readonly Chunk Classify = NativeFrames.Export<Chunk>("rd_transfer_chunk");

    // Disable FileStream's duplicate buffer. Each I/O already uses a full native chunk.
    internal const int FileBufferSize = 1;
    internal static bool ValidSize(long size) => Open(out _, 0, size) > 0;
    internal static bool Retry(long offset, int count, long written, long size) =>
        Classify(offset, count, written, size) switch
        {
            0 => false, 1 => true,
            -2 => throw new IOException("Unexpected offset. Query upload.status."),
            _ => throw new ArgumentException("Chunk outside declared file size.")
        };

    private sealed unsafe class Buffer : MemoryManager<byte>
    {
        private readonly nint data;
        private readonly int size;
        private nint handle;
        internal Buffer() => handle = Create(out data, out size);
        public override Span<byte> GetSpan()
        {
            ObjectDisposedException.ThrowIf(handle == 0, this);
            return new Span<byte>((void*)data, size);
        }
        public override MemoryHandle Pin(int index = 0)
        {
            if ((uint)index > GetSpan().Length) throw new ArgumentOutOfRangeException(nameof(index));
            return new MemoryHandle((void*)(data + index), default, this);
        }
        public override void Unpin() { }
        protected override void Dispose(bool disposing)
        {
            if (handle == 0) return;
            CryptographicOperations.ZeroMemory(GetSpan());
            Close(handle);
            handle = 0;
        }
        internal void Feed(int count, byte[] result)
        {
            if (Hash(handle, count, result) != 1) throw new InvalidDataException("Invalid hash input length.");
        }
    }

    internal static async Task<string> ReadChunkAsync(Stream file, CancellationToken ct)
    {
        using var buffer = new Buffer();
        int count = await file.ReadAsync(buffer.Memory, ct).ConfigureAwait(false);
        return Convert.ToBase64String(buffer.GetSpan()[..count]);
    }

    internal static async Task<string> HashAsync(Stream file, CancellationToken ct)
    {
        using var buffer = new Buffer();
        byte[] digest = new byte[32];
        int count;
        do
        {
            count = await file.ReadAsync(buffer.Memory, ct).ConfigureAwait(false);
            ct.ThrowIfCancellationRequested();
            buffer.Feed(count, digest);
        } while (count != 0);
        return Convert.ToHexString(digest);
    }

    internal static async Task CopyAsync(Stream source, Stream destination, long offset, long length,
        bool sending, Action<long> progress, CancellationToken ct)
    {
        int flight = Open(out var cursor, offset, length);
        if (flight <= 0) throw new ArgumentOutOfRangeException(nameof(offset));
        if (offset == length) return;
        using var buffer = new Buffer();
        using var lifetime = CancellationTokenSource.CreateLinkedTokenSource(ct);
        using var credits = new SemaphoreSlim(flight, flight);
        using var flushed = new SemaphoreSlim(0, flight);
        byte[] frame = new byte[15];
        int Acknowledge(long value)
        {
            lock (frame)
            {
                int size = Confirm(ref cursor, value, frame);
                return size > 0 ? size : throw new IOException("Unexpected transfer acknowledgement.");
            }
        }
        async Task ReadAcksAsync()
        {
            try
            {
                long confirmed;
                do
                {
                    await flushed.WaitAsync(lifetime.Token).ConfigureAwait(false);
                    confirmed = await NativeRpc.ReadAsync<long>(destination, lifetime.Token).ConfigureAwait(false);
                    Acknowledge(confirmed);
                    progress(confirmed);
                    credits.Release();
                } while (confirmed != length);
            }
            catch { lifetime.Cancel(); throw; }
        }
        var responses = sending ? ReadAcksAsync() : Task.CompletedTask;
        try
        {
            long end;
            do
            {
                if (sending) await credits.WaitAsync(lifetime.Token).ConfigureAwait(false);
                do
                {
                    int count;
                    lock (frame) count = Take(ref cursor, out end);
                    if (count <= 0) throw new InvalidDataException("Invalid transfer window.");
                    var chunk = buffer.Memory[..count];
                    await source.ReadExactlyAsync(chunk, lifetime.Token).ConfigureAwait(false);
                    await destination.WriteAsync(chunk, lifetime.Token).ConfigureAwait(false);
                } while (end == 0);
                await destination.FlushAsync(lifetime.Token).ConfigureAwait(false);
                if (sending) flushed.Release();
                else
                {
                    int size = Acknowledge(end);
                    await source.WriteAsync(frame.AsMemory(0, size), ct).ConfigureAwait(false);
                    await source.FlushAsync(ct).ConfigureAwait(false);
                    progress(end);
                }
            } while (end < length);
            await responses.ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested && lifetime.IsCancellationRequested)
        { await responses.ConfigureAwait(false); throw; }
        finally
        {
            lifetime.Cancel();
            try { await responses.ConfigureAwait(false); } catch { }
        }
    }
}
#endif
