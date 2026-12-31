#if RD_NATIVE_DESKTOP
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The signed managed client owns explicit connection files and legacy grants.
// The native viewer's encrypted lease must never be replayed by this adapter.
internal sealed class NativeCliRemote : IDisposable
{
    private RemoteClient? remote;
    private RemoteClient Client => remote ?? throw new InvalidOperationException("Missing authenticated client.");
    private Connection? saved;
    private ConnectedRemote? cached;
    private CancellationTokenSource? active;
    private Task<ConnectedReply>? pending;
    private CancellationTokenSource? stream;
    private IAsyncEnumerator<ScreenFrame>? frames;

    internal object? Invoke(NativeStartup.Job job, JsonElement request, CancellationTokenSource ct) =>
        InvokeAsync(job, request, ct).GetAwaiter().GetResult();

    private async Task<object?> InvokeAsync(NativeStartup.Job job, JsonElement request, CancellationTokenSource ct)
    {
        string config = job.Connection ?? RemoteClient.DefaultPath;
        string? localScope = job.Loopback ? job.Root ?? "" : null;
        IncidentLog Reports() => new(job.Root ?? Vault.DefaultRoot);
        JsonElement Input() => JsonSerializer.Deserialize<JsonElement>(request.Str("line"));
        var token = ct.Token;
        switch (request.Str("action"))
        {
            case "load":
                remote = RemoteClient.Load(config);
                return null;
            case "heartbeat":
                var heartbeat = await Client.HeartbeatAsync(token);
                bool compatible = RemoteClient.CompatibleTarget(Client.Connection, heartbeat);
                bool android = Client.Connection.IsAndroid;
                return new { compatible, android, legacy = !compatible && !android && RemoteClient.RequiresLegacyUpdate(heartbeat) };
            case "sync": return await SupportPlatform.SynchronizeAgentAsync(Client, token);
            case "upload": return await Client.UploadAsync(job.File, job.Path, token);
            case "download":
                await Client.DownloadAsync(job.Path, job.File, token);
                return null;
            case "screenshot": return RemoteClient.Require(await Client.CallAsync("screenshot", new { monitor = job.Monitor }, token));
            case "nextFrame":
                if (frames == null)
                {
                    stream = CancellationTokenSource.CreateLinkedTokenSource(token);
                    stream.CancelAfter(TimeSpan.FromSeconds(job.Seconds));
                    frames = LatestFrameStream.ReadAsync<ScreenFrame>((publish, ct) =>
                        Client.ReceiveFramesAsync(publish, job.Fps, job.Monitor, job.Seconds + 2, ct),
                        stream.Token).GetAsyncEnumerator();
                }
                try { return await frames.MoveNextAsync() ? frames.Current : null; }
                catch (OperationCanceledException) when (!token.IsCancellationRequested && stream!.IsCancellationRequested)
                { return null; }
            case "call":
                var args = Input().TryGetProperty("args", out var value) ? value : Json.Element(new { });
                return await Client.CallAsync(request.Str("operation"), args, token, request.Str("id"), request.Int("seconds"));
            case "cancelCall":
                await Client.CallAsync("cancel", new { id = request.Str("id") }, seconds: 5);
                return null;
            case "connected":
            case "startWorker":
                var input = Input();
                bool worker = request.Str("action") == "startWorker";
                active = CancellationTokenSource.CreateLinkedTokenSource(token);
                var lifetime = active.Token;
                pending = Task.Run(() => ConnectedCli.ExecuteAsync(input,
                    () => worker ? LoadWorker(config, job.Root) : new ConnectedRemote(RemoteClient.Load(config)),
                    lifetime, Reports, localScope));
                return null;
            case "complete": return pending!.IsCompleted;
            case "cancelWorker":
                active?.Cancel();
                return null;
            case "drain":
                try { return await pending!; }
                finally { active?.Dispose(); active = null; pending = null; }
            default: throw new InvalidDataException("Unknown remote transport request.");
        }
    }

    private ConnectedRemote LoadWorker(string config, string? scope)
    {
        string root = scope ?? Path.GetDirectoryName(Path.GetFullPath(config))!;
        new UpdateAdminStore(root).RequireController();
        // Re-read the protected grant for every command, pin it until reply.
        var connection = JsonSerializer.Deserialize<Connection>(Vault.Read(config), Json.Options)
            ?? throw new InvalidDataException("Missing saved connection.");
        if (cached == null || connection != saved)
        {
            saved = connection;
            cached = new ConnectedRemote(new RemoteClient(connection) { AdminRoot = root });
        }
        return cached;
    }

    public void Dispose()
    {
        // Interrupted input or malformed JSON can end the reader before drain.
        try { frames?.DisposeAsync().AsTask().GetAwaiter().GetResult(); }
        finally { stream?.Dispose(); }
        if (active == null) return;
        try { active.Cancel(); pending?.GetAwaiter().GetResult(); }
        finally { active.Dispose(); }
    }
}
#endif
