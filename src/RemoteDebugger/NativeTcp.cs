#if RD_NATIVE_DESKTOP
using System.Buffers.Binary;
using System.Net;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Text;

namespace RemoteDebugger;

// One Rust registry entry per listener or connected stream. Closing the ID
// also interrupts outstanding accepts and reads in the transport runtime.
internal sealed class NativeTcpHandle : SafeHandle
{
    internal const int Connect = 100, Listen = 101, Exclusive = 102, Accept = 103,
        Receive = 104, Peek = 105, Send = 106, Import = 107;
    internal IPEndPoint Endpoint { get; }

    internal NativeTcpHandle(NativeIo.Reply reply) : base(0, true)
    {
        SetHandle((nint)reply.Handle);
        if (IsInvalid || reply.Data.Length != 6)
        {
            Dispose();
            throw new IOException("Missing TCP endpoint.");
        }
        Endpoint = new IPEndPoint(new IPAddress(reply.Data.AsSpan(0, 4)),
            BinaryPrimitives.ReadUInt16BigEndian(reply.Data.AsSpan(4)));
    }

    public override bool IsInvalid => handle == 0;
    protected override bool ReleaseHandle() { NativeIo.Close(Connect, (ulong)handle); return true; }

    internal async Task<NativeIo.Reply> RunAsync(int op, ReadOnlyMemory<byte> data, int arg, CancellationToken ct)
    {
        ObjectDisposedException.ThrowIf(IsClosed, this);
        try { return await NativeIo.RunAsync(op, (ulong)handle, data, arg, ct).ConfigureAwait(false); }
        finally { GC.KeepAlive(this); }
    }
}

internal sealed class NativeTcpListener(IPAddress address, int port) : IDisposable
{
    private NativeTcpHandle? listener;
    internal bool ExclusiveAddressUse { get; init; }
    private NativeTcpHandle Active => listener ?? throw new ObjectDisposedException(nameof(NativeTcpListener));
    internal IPEndPoint LocalEndpoint => Active.Endpoint;

    internal void Start(int backlog = int.MaxValue)
    {
        byte[] endpoint = new byte[6];
        if (!address.TryWriteBytes(endpoint.AsSpan(0, 4), out _))
            throw new SocketException((int)SocketError.AddressFamilyNotSupported);
        BinaryPrimitives.WriteUInt16BigEndian(endpoint.AsSpan(4), checked((ushort)port));
        int op = ExclusiveAddressUse ? NativeTcpHandle.Exclusive : NativeTcpHandle.Listen;
        try
        {
            listener ??= new(NativeIo.RunAsync(op, 0, endpoint, backlog, default).GetAwaiter().GetResult());
        }
        catch (IOException ex) { throw ex.InnerException as SocketException ?? new SocketException((int)SocketError.SocketError); }
    }

    internal async Task<NativeTcp> AcceptTcpClientAsync(CancellationToken ct)
    {
        try { return new(await Active.RunAsync(NativeTcpHandle.Accept, default, 0, ct).ConfigureAwait(false)); }
        catch (IOException ex) { throw ex.InnerException as SocketException ?? new SocketException((int)SocketError.SocketError); }
    }

    internal void Stop() => Interlocked.Exchange(ref listener, null)?.Dispose();
    public void Dispose() => Stop();
}

internal sealed class NativeTcp(NativeIo.Reply reply) : Stream
{
    private readonly NativeTcpHandle socket = new(reply);
    internal IPEndPoint RemoteEndPoint => socket.Endpoint;
    internal Stream GetStream() => this;

    internal static async Task<NativeTcp> ConnectAsync(string host, int port, CancellationToken ct) =>
        new(await NativeIo.RunAsync(NativeTcpHandle.Connect, 0, Encoding.UTF8.GetBytes(host), port, ct).ConfigureAwait(false));

    internal static NativeTcp Import(byte[] protocol) =>
        new(NativeIo.RunAsync(NativeTcpHandle.Import, 0, protocol, 0, default).GetAwaiter().GetResult());

    internal ValueTask<int> PeekAsync(Memory<byte> buffer, CancellationToken ct) =>
        ReceiveAsync(NativeTcpHandle.Peek, buffer, ct);

    private async ValueTask<int> ReceiveAsync(int op, Memory<byte> buffer, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        if (buffer.IsEmpty) return 0;
        var result = await socket.RunAsync(op, default, Math.Min(buffer.Length, 65536), ct).ConfigureAwait(false);
        result.Data.AsMemory().CopyTo(buffer);
        return result.Data.Length;
    }

    public override ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken cancellationToken = default) =>
        ReceiveAsync(NativeTcpHandle.Receive, buffer, cancellationToken);
    public override ValueTask WriteAsync(ReadOnlyMemory<byte> buffer, CancellationToken cancellationToken = default) =>
        new(socket.RunAsync(NativeTcpHandle.Send, buffer, 0, cancellationToken));

    public override Task<int> ReadAsync(byte[] buffer, int offset, int count, CancellationToken cancellationToken) =>
        ReadAsync(buffer.AsMemory(offset, count), cancellationToken).AsTask();
    public override Task WriteAsync(byte[] buffer, int offset, int count, CancellationToken cancellationToken) =>
        WriteAsync(buffer.AsMemory(offset, count), cancellationToken).AsTask();
    public override int Read(byte[] buffer, int offset, int count) =>
        ReadAsync(buffer, offset, count, default).GetAwaiter().GetResult();
    public override void Write(byte[] buffer, int offset, int count) =>
        WriteAsync(buffer, offset, count, default).GetAwaiter().GetResult();

    protected override void Dispose(bool disposing)
    {
        if (disposing) socket.Dispose();
        base.Dispose(disposing);
    }

    public override bool CanRead => !socket.IsClosed;
    public override bool CanWrite => !socket.IsClosed;
    public override bool CanSeek => false;
    public override void Flush() { }
    public override Task FlushAsync(CancellationToken cancellationToken) =>
        cancellationToken.IsCancellationRequested ? Task.FromCanceled(cancellationToken) : Task.CompletedTask;
    public override long Length => throw new NotSupportedException();
    public override long Position { get => throw new NotSupportedException(); set => throw new NotSupportedException(); }
    public override long Seek(long offset, SeekOrigin origin) => throw new NotSupportedException();
    public override void SetLength(long value) => throw new NotSupportedException();
}
#endif
