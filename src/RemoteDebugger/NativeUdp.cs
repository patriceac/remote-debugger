#if RD_NATIVE_DESKTOP
using System.Buffers.Binary;
using System.Net;
using System.Net.Sockets;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class NativeUdp : IDisposable
{
    private ulong handle;

    internal NativeUdp(IPEndPoint local, bool multicast = false)
    {
        handle = Submit(400, 0, Packet(local), multicast ? 1 : 0, default).GetAwaiter().GetResult().Handle;
    }

    private static byte[] Packet(IPEndPoint endpoint, ReadOnlySpan<byte> payload = default)
    {
        var bytes = new byte[6 + payload.Length];
        if (!endpoint.Address.TryWriteBytes(bytes.AsSpan(0, 4), out _))
            throw new SocketException((int)SocketError.AddressFamilyNotSupported);
        BinaryPrimitives.WriteUInt16BigEndian(bytes.AsSpan(4), (ushort)endpoint.Port);
        payload.CopyTo(bytes.AsSpan(6));
        return bytes;
    }

    private static async Task<NativeIo.Reply> Submit(int op, ulong handle, byte[] input, int arg, CancellationToken ct)
    {
        try { return await NativeIo.RunAsync(op, handle, input, arg, ct).ConfigureAwait(false); }
        catch (IOException ex) when (ex.InnerException is SocketException socket) { throw socket; }
        catch (IOException) { throw new SocketException((int)SocketError.SocketError); }
    }

    internal async Task<UdpReceiveResult> ReceiveAsync(CancellationToken ct)
    {
        var data = (await Submit(401, Volatile.Read(ref handle), [], 0, ct).ConfigureAwait(false)).Data;
        if (data.Length < 6) throw new SocketException((int)SocketError.MessageSize);
        return new(data[6..], new IPEndPoint(new IPAddress(data.AsSpan(0, 4)),
            BinaryPrimitives.ReadUInt16BigEndian(data.AsSpan(4))));
    }

    internal Task SendAsync(byte[] payload, IPEndPoint target, CancellationToken ct) =>
        Submit(402, Volatile.Read(ref handle), Packet(target, payload), 0, ct);

    internal static async Task<byte[]?> ExchangeAsync(IPAddress local, IPEndPoint gateway, byte[] request, CancellationToken ct)
    {
        try
        {
            var data = Packet(new(local, 0), Packet(gateway, request));
            return (await Submit(403, 0, data, 0, ct).ConfigureAwait(false)).Data;
        }
        catch (SocketException) { ct.ThrowIfCancellationRequested(); return null; }
    }

    internal static async Task<(IPAddress Local, IPAddress Gateway)?> RouteAsync(IPAddress remote, CancellationToken ct)
    {
        var data = (await Submit(404, 0, Packet(new(remote, 443)), 0, ct).ConfigureAwait(false)).Data;
        return data.Length == 8 ? (new IPAddress(data.AsSpan(0, 4)), new IPAddress(data.AsSpan(4))) : null;
    }

    internal static async Task<WakeSendResult> WakeAsync(WakeSettings settings, CancellationToken ct)
    {
        var bytes = JsonSerializer.SerializeToUtf8Bytes(settings, Json.Options);
        byte[] data;
        try { data = (await NativeIo.RunAsync(405, 0, bytes, 0, ct).ConfigureAwait(false)).Data; }
        catch (IOException ex) { throw new IOException(UiText.WakeSendFailed, ex); }
        if (data.Length == 0) throw new IOException(UiText.WakeNoNetwork);
        return JsonSerializer.Deserialize<WakeSendResult>(data, Json.Options) ?? throw new IOException(UiText.WakeSendFailed);
    }

    internal static WakeAdapter[] WakeAdapters()
    {
        var data = NativeIo.RunAsync(407, 0, default, 0, default).GetAwaiter().GetResult().Data;
        return JsonSerializer.Deserialize<WakeAdapter[]>(data, Json.Options) ?? [];
    }

    internal static IEnumerable<string> LocalAddresses()
    {
        var data = Submit(406, 0, [], 0, default).GetAwaiter().GetResult().Data;
        for (int i = 0; i + 4 <= data.Length; i += 4)
            yield return new IPAddress(data.AsSpan(i, 4)).ToString();
    }

    ~NativeUdp() => Release();
    private void Release() => NativeIo.Close(400, Interlocked.Exchange(ref handle, 0));
    public void Dispose()
    {
        Release();
        GC.SuppressFinalize(this);
    }
}
#endif
