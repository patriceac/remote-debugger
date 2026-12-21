using System.Net.Http;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;
using FleetDevice = RemoteDebugger.MainForm.FleetDevice;

namespace RemoteDebugger;

// The relay owns membership and labels. Routes always come from local discovery.
internal static class ControllerRoster
{
    internal sealed record Row(string Fingerprint, string Name, string Platform);
    private sealed record Reply(Row[] Devices);
    private const int Limit = 128;
    private static readonly HttpClient Http = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(3), MaxResponseContentBufferSize = 128 * 1024 };

    private static Row? Normalize(Row? row, string? self)
    {
        if (row == null || !PairingExchange.ValidHash(row.Fingerprint) ||
            string.Equals(row.Fingerprint, self, StringComparison.OrdinalIgnoreCase) ||
            row.Platform is not ("windows" or "android") || string.IsNullOrWhiteSpace(row.Name) ||
            row.Name.Any(c => char.IsControl(c) || c is >= '\u2028' and <= '\u202e' or >= '\u2066' and <= '\u2069')) return null;
        var name = row.Name.Trim();
        const string suffix = " (Android)";
        while (name.EndsWith(suffix, StringComparison.Ordinal)) name = name[..^suffix.Length].TrimEnd();
        return name.Length is > 0 and <= 128 ? new(row.Fingerprint.ToUpperInvariant(), name, row.Platform) : null;
    }

    internal static byte[] RequestBody(string self, string? remove = null, Row? approve = null)
    {
        if (!PairingExchange.ValidHash(self) || remove != null && approve != null) throw new ArgumentException();
        var body = new Dictionary<string, object> { ["controllerFingerprint"] = self.ToUpperInvariant() };
        if (remove != null)
        {
            if (!PairingExchange.ValidHash(remove)) throw new ArgumentException(nameof(remove));
            body["remove"] = remove.ToUpperInvariant();
        }
        if (approve != null) body["approve"] = Normalize(approve, self) ?? throw new ArgumentException(nameof(approve));
        return JsonSerializer.SerializeToUtf8Bytes(body, Json.Options);
    }

    internal static async Task ApproveAsync(string root, Row device, CancellationToken ct)
    {
        var roster = await ExchangeAsync(root, ct, approve: device);
        if (roster == null || !roster.ContainsKey(device.Fingerprint)) throw new UnauthorizedAccessException("Device approval failed.");
    }

    internal static async Task<Dictionary<string, Row>?> ExchangeAsync(string root, CancellationToken ct,
        string? remove = null, Row? approve = null)
    {
        var relay = InternetSettings.Load(root);
        var self = AgentServer.StoredFingerprint(root);
        if (relay == null || self == null || PrivateAccess.IsRemoved(root, relay)) return null;
        byte[] body = RequestBody(self, remove, approve);
        string path = "/v1/roster?sha256=" + Convert.ToHexString(SHA256.HashData(body));
        using var request = new HttpRequestMessage(HttpMethod.Post, new Uri(new Uri(relay.RelayUrl), path))
            { Content = new ByteArrayContent(body) };
        request.Content.Headers.ContentType = new MediaTypeHeaderValue("application/json");
        DeviceProof.Authorize(request, body, root, relay);
        using var response = await Http.SendAsync(request, ct).ConfigureAwait(false);
        if (response.StatusCode == System.Net.HttpStatusCode.Gone)
            PrivateAccess.MarkRemoved(root, relay, self);
        if (!response.IsSuccessStatusCode) return null;
        return Parse(await response.Content.ReadAsByteArrayAsync(ct).ConfigureAwait(false), self, remove);
    }

    // A failed request or malformed snapshot must never be treated as an empty list.
    internal static Dictionary<string, Row>? Parse(byte[] bytes, string? self, string? remove = null)
    {
        var reply = JsonSerializer.Deserialize<Reply>(bytes, Json.Options);
        if (reply?.Devices is not { Length: <= Limit } rows) return null;
        var members = new Dictionary<string, Row>(StringComparer.OrdinalIgnoreCase);
        foreach (var entry in rows)
            if (Normalize(entry, null) is not { } row || !members.TryAdd(row.Fingerprint, row)) return null;
        if (remove != null && members.ContainsKey(remove)) return null;
        if (self != null) members.Remove(self);
        return members;
    }

    internal static List<Peer> Members(IEnumerable<Peer> live, Dictionary<string, Row>? rows, Dictionary<string, FleetDevice> cache)
    {
        var accepted = new List<Peer>();
        foreach (var peer in live)
        {
            if (rows != null)
            {
                if (rows.TryGetValue(peer.Fingerprint, out var row))
                    accepted.Add(peer with { Name = row.Name, Platform = row.Platform });
            }
            else if (cache.TryGetValue(peer.Fingerprint, out var saved))
                accepted.Add(peer with { Name = saved.Peer.Name, Platform = saved.Peer.Platform });
        }
        return accepted;
    }

    internal static bool Reconcile(Dictionary<string, FleetDevice> fleet, Dictionary<string, Row> members)
    {
        bool changed = false;
        foreach (var key in fleet.Keys.Where(key => !members.ContainsKey(key)).ToArray())
            changed |= fleet.Remove(key);
        foreach (var row in members.Values)
        {
            var old = fleet.GetValueOrDefault(row.Fingerprint);
            if (old != null)
            {
                if (old.Peer.Name == row.Name && old.Peer.Platform == row.Platform) continue;
                fleet[row.Fingerprint] = old with { Peer = old.Peer with { Name = row.Name, Platform = row.Platform } };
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
