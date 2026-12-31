#if RD_NATIVE_DESKTOP
using System.Buffers.Binary;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Net.WebSockets;
using System.Security.Cryptography;
using System.Text.Json;

namespace RemoteDebugger;

// Rust owns the connection, authentication handshake, framing and keepalive.
// The Stream adapter is also used with an injected WebSocket in transport tests.
internal sealed class NativeWebSocket(Dictionary<string, string> headers) : WebSocket
{
    private const int Connect = 200, Send = 201, Receive = 202, CloseOutput = 203;
    private readonly CancellationTokenSource lifetime = new();
    private readonly object sync = new();
    private ulong handle;
    private volatile WebSocketState state;
    private ReadOnlyMemory<byte> remaining;
    private WebSocketMessageType type;

    internal HttpStatusCode HttpStatusCode { get; private set; }
    public override WebSocketState State => state;
    public override string? SubProtocol => null;
    public override string? CloseStatusDescription => null;
    public override WebSocketCloseStatus? CloseStatus => state is WebSocketState.Closed or WebSocketState.CloseReceived
        ? WebSocketCloseStatus.NormalClosure : null;

    internal async Task ConnectAsync(Uri uri, CancellationToken ct)
    {
        lock (sync)
        {
            if (state != WebSocketState.None) throw new WebSocketException(WebSocketError.InvalidState);
            state = WebSocketState.Connecting;
        }
        byte[]? request = null;
        try
        {
            request = JsonSerializer.SerializeToUtf8Bytes(new { uri = uri.AbsoluteUri, headers, proxy = RdHttp.Proxy(uri) });
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token, ct);
            var result = await NativeIo.RunAsync(Connect, 0, request, 0, timeout.Token).ConfigureAwait(false);
            if (result.Handle == 0)
            {
                if (result.Data.Length == 2) HttpStatusCode = (HttpStatusCode)BinaryPrimitives.ReadUInt16LittleEndian(result.Data);
                throw new WebSocketException(WebSocketError.NotAWebSocket, "Internet session unavailable.");
            }
            lock (sync)
            {
                if (state != WebSocketState.Connecting || timeout.IsCancellationRequested)
                {
                    NativeIo.Close(Connect, result.Handle);
                    throw new OperationCanceledException(timeout.Token);
                }
                handle = result.Handle;
                state = WebSocketState.Open;
            }
        }
        catch (Exception ex) when (ex is IOException or SocketException or HttpRequestException)
        {
            throw new WebSocketException(WebSocketError.Faulted, "Internet session unavailable.", ex);
        }
        finally
        {
            if (request != null) CryptographicOperations.ZeroMemory(request);
            headers.Clear();
        }
    }

    private async Task<byte[]> ExchangeAsync(int op, ReadOnlyMemory<byte> data, int arg, CancellationToken ct)
    {
        ulong current;
        lock (sync)
        {
            if (handle == 0) throw new WebSocketException(WebSocketError.InvalidState);
            current = handle;
        }
        try
        {
            // Closing a native handle also cancels all operations on it.
            var result = await NativeIo.RunAsync(op, current, data, arg, ct).ConfigureAwait(false);
            return result.Data;
        }
        catch (OperationCanceledException) { Abort(); throw; }
        catch (IOException ex)
        {
            Abort();
            throw new WebSocketException(WebSocketError.ConnectionClosedPrematurely, "Internet connection interrupted.", ex);
        }
    }

    public override async ValueTask<ValueWebSocketReceiveResult> ReceiveAsync(Memory<byte> buffer, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        if (remaining.IsEmpty)
        {
            var frame = await ExchangeAsync(Receive, default, 0, ct).ConfigureAwait(false);
            if (frame.Length == 0 || frame[0] > (byte)WebSocketMessageType.Close)
                throw new WebSocketException(WebSocketError.InvalidMessageType);
            type = (WebSocketMessageType)frame[0];
            remaining = frame.AsMemory(1);
            if (type == WebSocketMessageType.Close)
            {
                lock (sync)
                    if (handle != 0) state = state == WebSocketState.CloseSent ? WebSocketState.Closed : WebSocketState.CloseReceived;
            }
        }
        int count = Math.Min(remaining.Length, buffer.Length);
        remaining[..count].CopyTo(buffer);
        remaining = remaining[count..];
        return new(count, type, remaining.IsEmpty);
    }

    public override async Task<WebSocketReceiveResult> ReceiveAsync(ArraySegment<byte> buffer, CancellationToken ct)
    {
        var item = await ReceiveAsync(buffer.AsMemory(), ct).ConfigureAwait(false);
        return new(item.Count, item.MessageType, item.EndOfMessage, CloseStatus, null);
    }

    public override ValueTask SendAsync(ReadOnlyMemory<byte> buffer, WebSocketMessageType messageType, bool endOfMessage, CancellationToken ct)
    {
        if (!endOfMessage || state != WebSocketState.Open) throw new WebSocketException(WebSocketError.InvalidState);
        return new(ExchangeAsync(Send, buffer, (int)messageType, ct));
    }

    public override Task SendAsync(ArraySegment<byte> buffer, WebSocketMessageType messageType, bool endOfMessage, CancellationToken ct) =>
        SendAsync(buffer.AsMemory(), messageType, endOfMessage, ct).AsTask();

    public override async Task CloseOutputAsync(WebSocketCloseStatus closeStatus, string? description, CancellationToken ct)
    {
        lock (sync)
        {
            if (state is WebSocketState.CloseSent or WebSocketState.Closed) return;
            if (state == WebSocketState.CloseReceived) { state = WebSocketState.Closed; return; }
            if (state != WebSocketState.Open) throw new WebSocketException(WebSocketError.InvalidState);
            state = WebSocketState.CloseSent;
        }
        await ExchangeAsync(CloseOutput, default, (int)closeStatus, ct).ConfigureAwait(false);
    }

    public override async Task CloseAsync(WebSocketCloseStatus closeStatus, string? description, CancellationToken ct)
    {
        await CloseOutputAsync(closeStatus, description, ct).ConfigureAwait(false);
        while (state == WebSocketState.CloseSent)
        {
            var frame = await ExchangeAsync(Receive, default, 0, ct).ConfigureAwait(false);
            if (frame.Length > 0 && frame[0] == (byte)WebSocketMessageType.Close) state = WebSocketState.Closed;
        }
    }

    public override void Abort()
    {
        ulong old;
        lock (sync)
        {
            if (state == WebSocketState.Aborted) return;
            if (state != WebSocketState.Closed) state = WebSocketState.Aborted;
            old = handle;
            handle = 0;
        }
        lifetime.Cancel();
        if (old != 0) NativeIo.Close(Connect, old);
    }

    public override void Dispose() => Abort();
}
#endif
