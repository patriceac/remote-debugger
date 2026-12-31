#if RD_NATIVE_DESKTOP
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// One instance per CLI invocation. Only the authenticated client, console and
// active asynchronous request cross the Rust command's individual steps.
internal sealed class NativeCliRemote : IDisposable
{
    private RemoteClient? remote;
    private RemoteClient Client => remote ?? throw new InvalidOperationException("Missing authenticated client.");
    private Connection? saved;
    private ConnectedRemote? cached;
    private CancellationTokenSource? active;
    private Task pending = Task.CompletedTask;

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
            case "screenshot":
                var data = RemoteClient.Require(await Client.CallAsync("screenshot", new { monitor = job.Monitor }, token));
                var frame = data.Deserialize<ScreenFrame>(Json.Options) ?? throw new InvalidDataException("Missing screenshot.");
                await File.WriteAllBytesAsync(job.File, Convert.FromBase64String(frame.Data), token);
                return new { frame.CapturedUtc, frame.Geometry, frame.EncodedWidth, frame.EncodedHeight, frame.CaptureEncodeMs, frame.CopyMs, frame.JpegMs };
            case "stream": return await NativeCliStream.CollectAsync(Client, job, token);
            case "newId": return Guid.NewGuid().ToString();
            case "call":
                var args = Input().TryGetProperty("args", out var value) ? value : Json.Element(new { });
                return await Client.CallAsync(request.Str("operation"), args, token, request.Str("id"), request.Int("seconds"));
            case "cancelCall":
                await Client.CallAsync("cancel", new { id = request.Str("id") }, seconds: 5);
                return null;
            case "file": return await File.ReadAllTextAsync(job.Request, token);
            case "line": return await Console.In.ReadLineAsync(token);
            case "stdin": return await Console.In.ReadToEndAsync(token);
            case "watch":
                _ = Task.Run(async () =>
                {
                    try { await Console.In.ReadToEndAsync(token); ct.Cancel(); }
                    catch (OperationCanceledException) { }
                    catch (ObjectDisposedException) { }
                });
                return null;
            case "connected":
                return await ConnectedCli.ExecuteAsync(Input(), () => new ConnectedRemote(RemoteClient.Load(config)),
                    token, Reports, localScope);
            case "startWorker":
                var input = Input();
                active = CancellationTokenSource.CreateLinkedTokenSource(token);
                var workerToken = active.Token;
                pending = Task.Run(async () =>
                {
                    var reply = await ConnectedCli.ExecuteAsync(input, () => LoadWorker(config, job.Root),
                        workerToken, Reports, localScope);
                    await Console.Out.WriteLineAsync(Json.Text(reply));
                    await Console.Out.FlushAsync();
                });
                return null;
            case "cancelWorker":
                active?.Cancel();
                return null;
            case "drain":
                try { await pending; }
                finally { active?.Dispose(); active = null; }
                return null;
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
        if (active == null) return;
        try { active.Cancel(); pending.GetAwaiter().GetResult(); }
        finally { active.Dispose(); }
    }
}
#endif
