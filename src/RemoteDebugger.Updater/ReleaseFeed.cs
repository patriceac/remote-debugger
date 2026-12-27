using System.Net;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;

namespace RemoteDebugger.Updater;

internal sealed class ReleaseFeed(X509Certificate2 identity)
{
    private static readonly HttpClient Http = new(new HttpClientHandler
    {
        AllowAutoRedirect = false, UseCookies = false, UseDefaultCredentials = false
    }) { Timeout = TimeSpan.FromSeconds(90), MaxResponseContentBufferSize = Manifest.ChunkSize };

    internal static X509Certificate2 LoadIdentity()
    {
        string path = Path.Combine(Paths.Data, "feed.pfx");
        if (!File.Exists(path))
        {
            using var rsa = RSA.Create(2048);
            var request = new CertificateRequest("CN=Remote Debugger Updater", rsa, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
            using var generated = request.CreateSelfSigned(DateTimeOffset.UtcNow.AddMinutes(-5), DateTimeOffset.UtcNow.AddYears(10));
            byte[] pfx = generated.Export(X509ContentType.Pfx);
            try { Durable.Save(path, pfx); }
            finally { CryptographicOperations.ZeroMemory(pfx); }
        }
        var identity = new X509Certificate2(path, (string?)null, X509KeyStorageFlags.EphemeralKeySet);
        var fingerprint = identity.GetCertHashString(HashAlgorithmName.SHA256);
        if (!File.Exists(WindowsFeed.Identity) || File.ReadAllText(WindowsFeed.Identity) != fingerprint)
        {
            File.Delete(WindowsFeed.Receipt);
            File.Delete(WindowsFeed.Enrolled);
            Durable.Save(WindowsFeed.Identity, Encoding.ASCII.GetBytes(fingerprint));
        }
        return identity;
    }

    internal async Task<byte[]> SendAsync(string route, CancellationToken ct, byte[]? body = null)
    {
        var requestPath = "/v1/windows/" + route;
        using var message = new HttpRequestMessage(body == null ? HttpMethod.Get : HttpMethod.Post, WindowsFeed.Origin + requestPath);
        if (body != null) message.Content = new ByteArrayContent(body) { Headers = { ContentType = new("application/json") } };
        foreach (var header in WindowsFeed.Headers(identity, message.Method.Method, requestPath, body ?? []))
            message.Headers.Add(header.Key, header.Value);
        using var response = await Http.SendAsync(message, ct);
        if (response.StatusCode != (body == null ? HttpStatusCode.OK : HttpStatusCode.NoContent))
            throw new HttpRequestException("Windows feed rejected the request.", null, response.StatusCode);
        return await response.Content.ReadAsByteArrayAsync(ct);
    }

    internal async Task<Manifest> CheckAsync(X509Certificate2 publisher, CancellationToken ct)
    {
        byte[] manifest = await SendAsync("latest.json", ct);
        if (manifest.Length > 4096) throw new InvalidDataException();
        return Manifest.Parse(manifest, publisher);
    }

    internal async Task ReportAsync(string state, string version, string sha256, CancellationToken ct)
    {
        var report = new { version, updaterVersion = typeof(ReleaseFeed).Assembly.GetName().Version!.ToString(3), state, sha256 };
        await SendAsync("report", ct, JsonSerializer.SerializeToUtf8Bytes(report));
    }

    internal async Task StageAsync(Manifest release, string destination, string publisher, CancellationToken ct)
    {
        try
        {
            using (var file = File.Create(destination))
            {
                for (int i = 0; file.Length < release.Size; i++)
                {
                    var bytes = await SendAsync($"{release.Sha256}/{i}.bin", ct);
                    if (bytes.Length != Math.Min(Manifest.ChunkSize, release.Size - file.Length))
                        throw new InvalidDataException("Incomplete update.");
                    await file.WriteAsync(bytes, ct);
                }
                file.Flush(true);
            }
            Package.Verify(destination, release.Version, release.Sha256, publisher);
        }
        catch { File.Delete(destination); throw; }
    }
}
