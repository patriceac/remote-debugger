using System.Net;
using System.Net.Http.Headers;
using System.Net.WebSockets;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record Target(string Fingerprint, bool AccessGate, string? SessionId, bool Signed);

internal sealed class MigrationRelay(InternetSettings settings)
{
    private static readonly HttpClient Http = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(7), MaxResponseContentBufferSize = 16384 };
    private static string Root => Vault.DefaultRoot;

    private async Task<byte[]> SendAsync(object? data, CancellationToken ct)
    {
        var uri = new Uri(new Uri(settings.RelayUrl), "/v1/windows-migration");
        using var request = new HttpRequestMessage(data == null ? HttpMethod.Get : HttpMethod.Post, uri);
        byte[] body = data == null ? [] : JsonSerializer.SerializeToUtf8Bytes(data, Json.Options);
        if (data != null)
        {
            request.Content = new ByteArrayContent(body);
            request.Content.Headers.ContentType = new MediaTypeHeaderValue("application/json");
        }
        DeviceProof.Authorize(request, body, Root, settings);
        using var response = await Http.SendAsync(request, ct);
        if (response.StatusCode != (data == null ? HttpStatusCode.OK : HttpStatusCode.NoContent))
            throw new HttpRequestException("Migration request refused.", null, response.StatusCode);
        return await response.Content.ReadAsByteArrayAsync(ct);
    }

    internal async Task<Target[]> ListAsync(CancellationToken ct)
    {
        using var json = JsonDocument.Parse(await SendAsync(null, ct));
        return json.RootElement.GetProperty("targets").Deserialize<Target[]>(Json.Options) ?? throw new InvalidDataException();
    }

    internal Task ArmAsync(IEnumerable<Approval> targets, CancellationToken ct) =>
        SendAsync(new { action = "arm", targets = targets.Select(t => new { t.Fingerprint, t.AccessGate }) }, ct);
    internal Task CompleteAsync(string fingerprint, CancellationToken ct) =>
        SendAsync(new { action = "complete", fingerprint }, ct);
    private Task AuthorizeAsync(Target target, CancellationToken ct) =>
        SendAsync(new { action = "authorize", target.Fingerprint, target.SessionId }, ct);

    internal async Task RenewAsync(Target target, CancellationToken ct)
    {
        if (!target.AccessGate) return;
        using var timer = new PeriodicTimer(TimeSpan.FromSeconds(8));
        while (await timer.WaitForNextTickAsync(ct))
        {
            try { await AuthorizeAsync(target, ct); }
            // A gap between streams has no live lease. The next pinned stream requests its own.
            catch (HttpRequestException e) when (e.StatusCode is HttpStatusCode.Conflict or null) { }
            catch (OperationCanceledException) when (!ct.IsCancellationRequested) { }
        }
    }

    internal RemoteClient LegacyClient(Target target, string sha256)
    {
        var connection = new Connection(InternetSettings.DisplayId(InternetSettings.SessionId(target.SessionId!)),
            443, target.Fingerprint, "", settings.RelayUrl);
        var uri = new UriBuilder(settings.Address(connection.Host, "upgrade"))
            { Query = "fingerprint=" + target.Fingerprint }.Uri;
        RemoteClient? client = null;
        client = new RemoteClient(connection, sha256, async (route, ct) =>
        {
            var socket = settings.Socket(uri, Root);
            Stream? tls = null;
            try
            {
                foreach (var header in settings.ControllerHeaders(uri.PathAndQuery, Root))
                    socket.Options.SetRequestHeader(header.Key, header.Value);
                await socket.ConnectAsync(uri, ct);
                if (await WebSocketStream.ReadTextAsync(socket, ct) != "ready") throw new IOException();
                tls = await client!.OpenAuthenticatedTransportOnceAsync(route, Root, ct, new WebSocketStream(socket));
                // A legacy registration is untrusted until the inner TLS certificate is pinned.
                if (target.AccessGate) await AuthorizeAsync(target, ct);
                return tls;
            }
            catch
            {
                if (tls != null) await tls.DisposeAsync();
                socket.Dispose();
                throw;
            }
        });
        return client;
    }
}
