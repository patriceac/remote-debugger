using System.Collections.Concurrent;
using System.Net;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
#if RD_NATIVE_DESKTOP
using TcpClient = RemoteDebugger.NativeTcp;
using TcpListener = RemoteDebugger.NativeTcpListener;
#endif

namespace RemoteDebugger;

// The phone initiates TCP through its carrier NAT but remains the authenticated TLS server.
internal sealed class PhoneWan(IPAddress phoneIp, string controllerIp) : IDisposable
{
    private static readonly ConcurrentDictionary<(TcpListener? Listener, IPAddress Ip, string Ticket), TaskCompletionSource<Stream>> Pending = new();
    private readonly AutomaticWan mapping = new(phoneCallback: NativeStandby.Installed);
    private readonly CancellationTokenSource lifetime = new();
    private readonly SemaphoreSlim gate = new(1, 1);
    private Func<Stream?, CancellationToken, Task<Stream>> open = null!;
    private Stream? control;
    private int disposed;

    internal bool Active => Volatile.Read(ref control) != null && mapping.Active && !lifetime.IsCancellationRequested;

    internal async Task<bool> StartAsync(Func<Stream?, string, int, CancellationToken, Task> request,
        Func<Stream, CancellationToken, Task<Stream>> authenticate, CancellationToken ct)
    {
        using var startup = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token, ct);
        bool started = false;
        try
        {
            var endpoint = await mapping.RequestAsync(phoneIp.ToString(), controllerIp, lifetime.Token, startup.Token).ConfigureAwait(false);
            if (endpoint == null || endpoint.Port is < 1024 or > 65535) return false;
            var listener = mapping.CallbackListener;
            if (NativeStandby.Installed && listener == null) return false;
            open = (channel, token) => CallbackAsync(phoneIp, (ticket, deadline) =>
                request(channel, ticket, endpoint.Port, deadline), authenticate, token, listener);
            control = await open(null, startup.Token).ConfigureAwait(false);
            startup.Token.ThrowIfCancellationRequested();
            mapping.ObserveDirect(phoneIp);
            return started = Active;
        }
        catch (Exception) when (!ct.IsCancellationRequested) { return false; }
        finally { if (!started) Dispose(); }
    }

    internal async Task<Stream> OpenAsync(CancellationToken ct)
    {
        using var operation = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token, ct);
        await gate.WaitAsync(operation.Token).ConfigureAwait(false);
        try
        {
            if (control is not { } channel || !mapping.Active) throw new IOException("Phone callback unavailable.");
            return await open(channel, operation.Token).ConfigureAwait(false);
        }
        catch { Dispose(); throw; }
        finally { gate.Release(); }
    }

    internal static async Task<Stream> CallbackAsync(IPAddress source, Func<string, CancellationToken, Task> request,
        Func<Stream, CancellationToken, Task<Stream>> authenticate, CancellationToken ct, TcpListener? listener = null)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(8));
        string ticket = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
        var incoming = new TaskCompletionSource<Stream>(TaskCreationOptions.RunContinuationsAsynchronously);
        if (!Pending.TryAdd((listener, source, ticket), incoming)) throw new IOException("Could not register phone callback.");
        try
        {
            await request(ticket, timeout.Token).ConfigureAwait(false);
            // Standby owns the normal RD port in another process. Accept only while
            // this controller has a pending request, never dispatch ordinary RPCs.
            while (listener != null && !incoming.Task.IsCompleted)
            {
                var tcp = await listener.AcceptTcpClientAsync(timeout.Token).ConfigureAwait(false);
                try
                {
#if RD_NATIVE_DESKTOP
                    if (!source.Equals(tcp.RemoteEndPoint.Address)) continue;
#else
                    if (tcp.Client.RemoteEndPoint is not IPEndPoint peer || !source.Equals(peer.Address)) continue;
                    tcp.NoDelay = true;
#endif
                    await TryAcceptAsync(tcp, source, timeout.Token, listener).ConfigureAwait(false);
                }
                finally { if (!incoming.Task.IsCompletedSuccessfully) tcp.Dispose(); }
            }
            var raw = await incoming.Task.WaitAsync(timeout.Token).ConfigureAwait(false);
            return await authenticate(raw, timeout.Token).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            // A socket can arrive before the request reply, even when the reply ultimately fails.
            if (!incoming.TrySetCanceled()) (await incoming.Task.ConfigureAwait(false)).Dispose();
            if (ex is OperationCanceledException && !ct.IsCancellationRequested)
                throw new IOException("Phone callback timed out.", ex);
            throw;
        }
        finally { Pending.TryRemove((listener, source, ticket), out _); }
    }

    internal static async Task<bool> TryAcceptAsync(TcpClient tcp, IPAddress? source, CancellationToken ct, TcpListener? listener = null)
    {
        if (source == null || Pending.IsEmpty || !Pending.Any(p => p.Key.Listener == listener && p.Key.Ip.Equals(source))) return false;
        try
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            timeout.CancelAfter(TimeSpan.FromSeconds(3));
            byte[] header = new byte[65];
#if RD_NATIVE_DESKTOP
            if (await tcp.PeekAsync(header.AsMemory(0, 1), timeout.Token).ConfigureAwait(false) == 0)
#else
            if (await tcp.Client.ReceiveAsync(header.AsMemory(0, 1), SocketFlags.Peek, timeout.Token).ConfigureAwait(false) == 0)
#endif
                throw new EndOfStreamException();
            if (header[0] != (byte)'R') return false;
            var stream = tcp.GetStream();
            await stream.ReadExactlyAsync(header, timeout.Token).ConfigureAwait(false);
            string ticket = Encoding.ASCII.GetString(header, 1, 64);
            // The returned stream owns the socket. Only the first matching callback can claim it.
            if (!Pending.TryRemove((listener, source, ticket), out var incoming) || !incoming.TrySetResult(stream)) tcp.Dispose();
        }
        catch (Exception ex) when (ex is IOException or SocketException or OperationCanceledException or ObjectDisposedException)
        {
            tcp.Dispose();
        }
        return true;
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref disposed, 1) == 0)
        {
            lifetime.Cancel();
            _ = mapping.Stop();
            lifetime.Dispose();
        }
        Interlocked.Exchange(ref control, null)?.Dispose();
    }
}
