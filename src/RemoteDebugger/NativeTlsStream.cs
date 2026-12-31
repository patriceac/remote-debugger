#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;

namespace RemoteDebugger;

// Rust owns TLS. Windows retains the certificate key handles, application
// authorization callbacks and cancellable I/O on the existing duplex transport.
internal sealed class NativeTlsStream(Stream transport, bool leaveOpen, Func<X509Certificate2, bool> authorize) : Stream
{
    private delegate int Verify(nint data, nuint length);
    private unsafe delegate int Sign(ushort scheme, byte* message, nuint length, byte* signature, nuint capacity);
    private delegate nint Open(int server, byte[] cert, nuint length, Sign sign, Verify verify);
    private unsafe delegate int Step(Session session, int op, byte* data, int length);
    private delegate void CloseSession(nint handle);
    private static readonly Open Create = NativeFrames.Export<Open>("rd_tls_open");
    private static readonly Step Advance = NativeFrames.Export<Step>("rd_tls_step");
    private static readonly CloseSession Release = NativeFrames.Export<CloseSession>("rd_tls_close");

    private sealed class Session : SafeHandle
    {
        private readonly Verify verify;
        private readonly Sign sign;

        internal unsafe Session(X509Certificate2 cert, bool server, Func<X509Certificate2, bool> authorize) : base(0, true)
        {
            verify = (data, length) =>
            {
                try
                {
                    using var peer = new X509Certificate2(new ReadOnlySpan<byte>((void*)data, checked((int)length)));
                    return authorize(peer) ? 1 : 0;
                }
                catch { return 0; }
            };
            sign = (scheme, message, length, signature, capacity) =>
            {
                try
                {
                    var bytes = new ReadOnlySpan<byte>(message, checked((int)length));
                    var output = new Span<byte>(signature, checked((int)capacity));
                    if (!server && scheme == 0x0403)
                    {
                        using var key = cert.GetECDsaPrivateKey();
                        return key != null && key.TrySignData(bytes, output, HashAlgorithmName.SHA256,
                            DSASignatureFormat.Rfc3279DerSequence, out int n) ? n : 0;
                    }
                    if (!server) return 0;
                    var hash = scheme switch
                    {
                        0x0804 or 0x0401 => HashAlgorithmName.SHA256,
                        0x0805 or 0x0501 => HashAlgorithmName.SHA384,
                        0x0806 or 0x0601 => HashAlgorithmName.SHA512,
                        _ => throw new CryptographicException()
                    };
                    using var rsa = cert.GetRSAPrivateKey();
                    return rsa != null && rsa.TrySignData(bytes, output, hash,
                        scheme >= 0x0804 ? RSASignaturePadding.Pss : RSASignaturePadding.Pkcs1, out int size) ? size : 0;
                }
                catch { return 0; }
            };
            byte[] der = cert.RawData;
            SetHandle(Create(server ? 1 : 0, der, (nuint)der.Length, sign, verify));
            if (IsInvalid) throw new AuthenticationException("Cannot initialize TLS.");
        }

        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { Release(handle); return true; }
    }

    private readonly SemaphoreSlim reader = new(1, 1), writer = new(1, 1);
    private readonly byte[] received = new byte[16384], outgoing = new byte[32768];
    private int start, end, closed;
    private Session? session;
    private Session Active => session ?? throw new InvalidOperationException("TLS has not started.");
    private unsafe int State() => Advance(Active, 0, null, 0);
    private unsafe int StepBuffer(int op, Span<byte> bytes)
    {
        fixed (byte* p = bytes) return Advance(Active, op, p, bytes.Length);
    }
    private unsafe int Encrypt(ReadOnlySpan<byte> bytes)
    {
        fixed (byte* p = bytes) return Advance(Active, 4, p, bytes.Length);
    }

    internal async Task AuthenticateAsync(X509Certificate2 local, bool server, CancellationToken ct)
    {
        if (session != null) throw new InvalidOperationException("TLS already started.");
        session = new Session(local, server, authorize);
        while (true)
        {
            ct.ThrowIfCancellationRequested();
            await DrainAsync(ct).ConfigureAwait(false);
            await transport.FlushAsync(ct).ConfigureAwait(false);
            int state = State();
            if (state < 0) throw new AuthenticationException("Invalid TLS session.");
            if ((state & 1) == 0) return;
            if (!await FeedAsync(ct).ConfigureAwait(false))
                throw new AuthenticationException("Peer disconnected during TLS negotiation.");
        }
    }

    private async ValueTask<bool> FeedAsync(CancellationToken ct)
    {
        if (start == end)
        {
            start = 0;
            end = await transport.ReadAsync(received, ct).ConfigureAwait(false);
            if (end == 0) return false;
        }
        int used = StepBuffer(1, received.AsSpan(start, end - start));
        if (used <= 0) throw new AuthenticationException("TLS peer authentication or record validation failed.");
        start += used;
        return true;
    }

    private async ValueTask DrainAsync(CancellationToken ct)
    {
        while ((State() & 2) != 0)
        {
            int n = StepBuffer(2, outgoing);
            if (n <= 0) throw new IOException("TLS record write failed.");
            await transport.WriteAsync(outgoing.AsMemory(0, n), ct).ConfigureAwait(false);
        }
    }

    public override async ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken ct = default)
    {
        if (buffer.IsEmpty) return 0;
        await reader.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            while (true)
            {
                int n = StepBuffer(3, buffer.Span);
                if (n >= 0) return n;
                if (n != -2) throw new IOException("TLS record read failed.");
                if (!await FeedAsync(ct).ConfigureAwait(false))
                    throw new EndOfStreamException("TLS transport ended without a close notification.");
                // Never wait behind a blocked application write on the read path.
                // Both peers may be sending more than their socket buffers hold.
                if ((State() & 2) != 0 && writer.Wait(0))
                {
                    try
                    {
                        await DrainAsync(ct).ConfigureAwait(false);
                        await transport.FlushAsync(ct).ConfigureAwait(false);
                    }
                    finally { writer.Release(); }
                }
            }
        }
        finally { reader.Release(); }
    }

    public override async ValueTask WriteAsync(ReadOnlyMemory<byte> buffer, CancellationToken ct = default)
    {
        await writer.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            while (!buffer.IsEmpty)
            {
                int n = Encrypt(buffer.Span);
                if (n <= 0) throw new IOException("TLS record encryption failed.");
                buffer = buffer[n..];
                await DrainAsync(ct).ConfigureAwait(false);
            }
        }
        finally { writer.Release(); }
    }

    public override async Task FlushAsync(CancellationToken ct)
    {
        await writer.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            await DrainAsync(ct).ConfigureAwait(false);
            await transport.FlushAsync(ct).ConfigureAwait(false);
        }
        finally { writer.Release(); }
    }

    public override bool CanRead => Volatile.Read(ref closed) == 0 && transport.CanRead;
    public override bool CanWrite => Volatile.Read(ref closed) == 0 && transport.CanWrite;
    public override bool CanSeek => false;
    public override long Length => throw new NotSupportedException();
    public override long Position { get => throw new NotSupportedException(); set => throw new NotSupportedException(); }
    public override long Seek(long offset, SeekOrigin origin) => throw new NotSupportedException();
    public override void SetLength(long value) => throw new NotSupportedException();
    public override void Flush() => FlushAsync(CancellationToken.None).GetAwaiter().GetResult();
    public override int Read(byte[] buffer, int offset, int count) => ReadAsync(buffer.AsMemory(offset, count)).AsTask().GetAwaiter().GetResult();
    public override void Write(byte[] buffer, int offset, int count) => WriteAsync(buffer.AsMemory(offset, count)).AsTask().GetAwaiter().GetResult();
    public override Task<int> ReadAsync(byte[] buffer, int offset, int count, CancellationToken ct) => ReadAsync(buffer.AsMemory(offset, count), ct).AsTask();
    public override Task WriteAsync(byte[] buffer, int offset, int count, CancellationToken ct) => WriteAsync(buffer.AsMemory(offset, count), ct).AsTask();
    public override async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref closed, 1) != 0) return;
        session?.Dispose();
        if (!leaveOpen) await transport.DisposeAsync().ConfigureAwait(false);
        GC.SuppressFinalize(this);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing && Interlocked.Exchange(ref closed, 1) == 0)
        {
            session?.Dispose();
            if (!leaveOpen) transport.Dispose();
        }
        base.Dispose(disposing);
    }
}
#endif
