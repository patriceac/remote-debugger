using System.Net.Http;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;
using FleetDevice = RemoteDebugger.MainForm.FleetDevice;

namespace RemoteDebugger;

// Shared history contains identities and display labels only. Routes always come from local discovery.
internal static class ControllerRoster
{
    internal sealed record Row(string Fingerprint, string Name, string Platform);
    private sealed record Reply(Row[] Devices);
    private const int Limit = 128;
    private static readonly HttpClient Http = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(3), MaxResponseContentBufferSize = 128 * 1024 };

    private static Row? Normalize(Row? row, string? self, string? host = null)
    {
        if (row == null || !PairingExchange.ValidHash(row.Fingerprint) ||
            string.Equals(row.Fingerprint, self, StringComparison.OrdinalIgnoreCase) ||
            row.Platform is not ("windows" or "android") || string.IsNullOrWhiteSpace(row.Name) ||
            row.Name.Any(c => char.IsControl(c) || c is >= '\u2028' and <= '\u202e' or >= '\u2066' and <= '\u2069')) return null;
        var name = row.Name.Trim();
        const string suffix = " (Android)";
        while (name.EndsWith(suffix, StringComparison.Ordinal)) name = name[..^suffix.Length].TrimEnd();
        if (string.Equals(name, host, StringComparison.OrdinalIgnoreCase)) return null;
        if (InternetSettings.IsSupportId(name))
        {
            try { _ = InternetSettings.SessionId(name); return null; }
            catch (ArgumentException) { /* Ordinary device names can also begin with RD-. */ }
        }
        return name.Length is > 0 and <= 128 ? new(row.Fingerprint.ToUpperInvariant(), name, row.Platform) : null;
    }

    internal static Row[] Snapshot(IEnumerable<FleetDevice> fleet, string? self) => fleet
        .Where(d => !d.Removed)
        .Select(d => Normalize(new(d.Peer.Fingerprint, d.Peer.Name, d.Peer.IsAndroid ? "android" : "windows"), self, d.Peer.Host))
        .OfType<Row>().Take(Limit).ToArray();

    internal static async Task<Row[]> ExchangeAsync(string root, Row[] known, CancellationToken ct)
    {
        var relay = InternetSettings.Load(root);
        if (relay == null || string.IsNullOrEmpty(relay.SecurityId)) return [];
        byte[] body = JsonSerializer.SerializeToUtf8Bytes(new { known }, Json.Options);
        string path = "/v1/roster?sha256=" + Convert.ToHexString(SHA256.HashData(body));
        using var request = new HttpRequestMessage(HttpMethod.Post, new Uri(new Uri(relay.RelayUrl), path))
            { Content = new ByteArrayContent(body) };
        request.Content.Headers.ContentType = new MediaTypeHeaderValue("application/json");
        request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", relay.AccessKey);
        foreach (var header in relay.ControllerHeaders(path, root)) request.Headers.Add(header.Key, header.Value);
        using var response = await Http.SendAsync(request, ct).ConfigureAwait(false);
        if (!response.IsSuccessStatusCode) return [];
        var bytes = await response.Content.ReadAsByteArrayAsync(ct).ConfigureAwait(false);
        var reply = JsonSerializer.Deserialize<Reply>(bytes, Json.Options);
        return reply?.Devices is { Length: <= Limit } rows ? rows : [];
    }

    internal static bool Merge(Dictionary<string, FleetDevice> fleet, Row[] rows, string? self, Func<string, bool> removed)
    {
        bool changed = false;
        foreach (var entry in rows)
        {
            if (Normalize(entry, self) is not { } row || removed(row.Fingerprint)) continue;
            var old = fleet.GetValueOrDefault(row.Fingerprint);
            if (old is { Online: true } or { Removed: true }) continue;
            if (old != null)
            {
                if (old.Peer.Name == row.Name || old.Peer.IsAndroid != (row.Platform == "android")) continue;
                fleet[row.Fingerprint] = old with { Peer = old.Peer with { Name = row.Name } };
            }
            else
            {
                var peer = new Peer(row.Name, "", 0, row.Fingerprint, Platform: row.Platform);
                fleet.Add(row.Fingerprint, new FleetDevice(peer, State: "offline"));
            }
            changed = true;
        }
        return changed;
    }
}
