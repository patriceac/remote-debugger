#if RD_NATIVE_DESKTOP
using System.Net;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;
using Wire = RemoteDebugger.NativeRpc;

namespace RemoteDebugger;

// Rust owns ordering, eligibility, cooldowns and probe scheduling. No token,
// certificate or stream is serialized with the endpoint metadata.
internal sealed class NativeRouting
{
    private delegate int Advance(byte[] input, nuint length, [Out] byte[] output, nuint capacity);
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_route_step");
    private readonly object sync = new();
    private JsonElement? book;

    internal static object Describe(Connection route) => new
    {
        direct = route.DirectHost.Length == 0 ? null : new DirectEndpoint(route.DirectHost, route.DirectPort),
        wan = route.WanEndpoint, mapped = route.TemporaryWan, relay = route.RelayUrl.Length != 0,
        android = route.IsAndroid, paired = route.Token.Length != 0, phone = route.PhoneWan?.Active == true
    };

    internal JsonElement Apply(object command)
    {
        lock (sync)
        {
            var input = JsonSerializer.SerializeToUtf8Bytes(new { book, now = Environment.TickCount64, command }, Json.Options);
            var output = new byte[checked(2 * input.Length + 2048)];
            int count = Step(input, (nuint)input.Length, output, (nuint)output.Length);
            if (count < 1 || count > output.Length) throw new InvalidDataException("Invalid route plan.");
            using var json = JsonDocument.Parse(output.AsMemory(0, count));
            book = json.RootElement[0].Clone();
            return json.RootElement[1].Clone();
        }
    }

    internal void Record(DirectEndpoint endpoint, bool ok) => Apply(new { op = "record", endpoint, ok });
}

public sealed partial class InternetAgent
{
    private readonly NativeRouting relay = new();

    // Serialize control, heartbeat and standby callbacks with publication of the
    // corresponding status. The authenticated channel handler runs outside it.
    private JsonElement Step(object notification)
    {
        lock (relay)
        {
            var result = relay.Apply(new { op = "relay", @event = notification });
            if (result.TryGetProperty("invalid", out _)) throw new IOException("Invalid relay message.");
            if (result.TryGetProperty("ip", out var ip)) PublicIp = ip.GetString()!;
            Connected = result.GetProperty("connected").GetBoolean();
            if (Connected) Error = "";
            if (result.TryGetProperty("abort", out var abort) && abort.GetBoolean()) control?.Abort();
            return result;
        }
    }

    internal void SetAutomaticWan(bool value) => Step(new { kind = "wan", value });
    public void SetEnabled(bool value) => Step(new { kind = "enabled", value });
    private Registration Begin() => Step(new { kind = "begin", pending = UpdateTrial.IsPending })
        .Deserialize<Registration>(Json.Options)!;
    private bool Current(Registration plan) => Step(new { kind = "attach", plan.Wan }).GetProperty("attach").GetBoolean();
    private TimeSpan Closed() => TimeSpan.FromMilliseconds(Step(new { kind = "closed", jitter = Random.Shared.NextDouble() })
        .GetProperty("delay").GetDouble());
    private string[] Pulse()
    {
        var plan = Step(new { kind = "pulse", pending = UpdateTrial.IsPending });
        return plan.TryGetProperty("send", out var send) ? send.Deserialize<string[]>(Json.Options)! : [];
    }
    private void Receive(string text) => Deliver(Step(new { kind = "message", text }));
    internal void ReceiveFromStandby(NativeDelivery delivery) => Deliver(Step(new
    {
        kind = "standby", delivery.Connected, ip = delivery.PublicIp, delivery.Channel, controller = delivery.ControllerIp
    }));
    private void Deliver(JsonElement plan)
    {
        if (plan.TryGetProperty("channel", out var channel))
            _ = OpenChannelAsync(channel.GetString()!, plan.Str("controller"));
    }
    private void Release() => Step(new { kind = "release" });
    public void Dispose() { stop.Cancel(); Step(new { kind = "stop" }); }
}

public sealed partial class RemoteClient
{
    // The local profile, saved grant lock, and any resumed transport must
    // share one owner. A pairing code or bearer never crosses the host ABI.
    internal static async Task<string> PairFromConsoleAsync(string root, Peer peer, string pin,
        string connection, CancellationToken ct)
    {
        new UpdateAdminStore(root).RequireController();
        if (pin.Length > 0 && !Safety.Equal(peer.Fingerprint, pin))
            throw new System.Security.Authentication.AuthenticationException("The selected device's identity changed.");
        bool privateProfile = InternetSettings.Load(root) != null;
        if (privateProfile && peer.SupportId.Length == 0) throw new InvalidOperationException(UiText.PrivateLanPeerNeedsUpdate);
        var client = new RemoteClient(InternetSettings.Target(peer, root)) { AdminRoot = root };
        string code = privateProfile ? "" : (await Console.In.ReadLineAsync(ct) ?? "").Trim();
        await client.PairAsync(code, ct);
        if (client.Connection.RelayUrl.Length > 0)
        {
            try { await client.TryPreferDirectAsync(await client.GetDirectEndpointsAsync(ct), ct); }
            catch (Exception) when (!ct.IsCancellationRequested) { } // The paired relay remains valid.
        }
        ct.ThrowIfCancellationRequested();
        client.Save(connection);
        return connection;
    }

    private sealed record Attempt(string Kind, string Name, DirectEndpoint? Endpoint, int Timeout);
    private sealed record ProbeGroup(int Index, int Timeout, DirectEndpoint[] Endpoints);

    internal static IEnumerable<DirectEndpoint> PreferredDirectEndpoints(Connection route) =>
        new NativeRouting().Apply(new { op = "preferred", route = NativeRouting.Describe(route) })
            .Deserialize<DirectEndpoint[]>(Json.Options)!;

    private static Connection Direct(Connection target, DirectEndpoint endpoint) =>
        target with { Host = endpoint.Host, Port = endpoint.Port, RelayUrl = "", DirectHost = "", DirectPort = 0 };

    private async Task<Stream> OpenTransportAsync(CancellationToken ct, Action<string>? selectedRoute)
    {
        RequireController();
        if (discoverRoutes) await RefreshRoutesIfNeededAsync(ct).ConfigureAwait(false);
        var target = Connection;
        var attempts = routing.Apply(new
        {
            op = "open", route = NativeRouting.Describe(target), exclusive = DirectOnly,
            primary = new DirectEndpoint(target.Host, target.Port),
            phone = target.PhoneWan?.Active == true && AutomaticWan.Enabled(AdminRoot)
        }).Deserialize<Attempt[]>(Json.Options)!;
        Exception? lastError = null;
        foreach (var attempt in attempts)
        {
            // Give the initial transport its caller's token, including when
            // already cancelled. Never start a fallback after cancellation.
            if (lastError != null) ct.ThrowIfCancellationRequested();
            Stream stream;
            if (attempt.Kind == "relay")
            {
                target.PhoneWan?.Dispose();
                var relay = target with { DirectHost = "", DirectPort = 0, PhoneWan = null };
                if (ReferenceEquals(Connection, target)) Connection = relay;
                stream = await transportFactory(relay, ct).ConfigureAwait(false);
            }
            else if (attempt.Kind == "primary")
                stream = await transportFactory(target, ct).ConfigureAwait(false);
            else
            {
                try
                {
                    if (attempt.Kind == "phone")
                    {
                        stream = await target.PhoneWan!.OpenAsync(ct).ConfigureAwait(false);
                        WanLatency.Frame("callbackReady", 1, DateTimeOffset.UnixEpoch);
                    }
                    else
                    {
                        var endpoint = attempt.Endpoint!;
                        var direct = attempt.Kind == "exclusive" ? Direct(target, endpoint) :
                            target with { DirectHost = endpoint.Host, DirectPort = endpoint.Port };
                        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
                        timeout.CancelAfter(attempt.Timeout);
                        stream = await transportFactory(direct, timeout.Token).ConfigureAwait(false);
                        if (attempt.Kind == "direct" && ReferenceEquals(Connection, target)) Connection = direct;
                    }
                }
                catch (Exception ex) when (!ct.IsCancellationRequested)
                {
                    lastError = ex;
                    if (attempt.Kind == "direct") routing.Record(attempt.Endpoint!, false);
                    if (attempt.Kind != "exclusive") RouteFailed?.Invoke(this, attempt.Name, ex);
                    continue;
                }
            }
            ActiveRoute = attempt.Name;
            selectedRoute?.Invoke(attempt.Name);
            return stream;
        }
        ct.ThrowIfCancellationRequested();
        throw new IOException("No direct LAN/WAN route is available. The automatic update will retry later.", lastError);
    }

    internal async Task<IReadOnlyList<DirectEndpoint>> GetDirectEndpointsAsync(CancellationToken ct = default, bool includeWan = true)
    {
        var before = Connection;
        if (before.RelayUrl.Length == 0) return [];
        bool automaticWan = includeWan && (!before.IsAndroid || AutomaticWan.Enabled(AdminRoot));
        WanLatency.Frame("candidatesStart", -1, DateTimeOffset.UnixEpoch);
        var data = Require(await CallAsync("connection.candidates", new { automaticWan }, ct, seconds: 10).ConfigureAwait(false));
        var target = Connection;
        if (before.Token != target.Token || before.Fingerprint != target.Fingerprint) return [];
        var offers = routing.Apply(new { op = "offers", route = NativeRouting.Describe(target), data, wan = includeWan, phone = automaticWan });
        if (!ReferenceEquals(target, Connection)) return [];
        var reverse = offers.GetProperty("reverse");
        reverseOffer = reverse.ValueKind == JsonValueKind.Null ? null :
            (IPAddress.Parse(reverse.Str("phone")), reverse.Str("controller"));
        WanLatency.Frame("candidatesReady", reverseOffer.HasValue ? 1 : 0, DateTimeOffset.UnixEpoch);
        var mapped = offers.GetProperty("mapped").Deserialize<DirectEndpoint>(Json.Options);
        if (mapped != target.TemporaryWan) Connection = target with { TemporaryWan = mapped };
        return offers.GetProperty("candidates").Deserialize<DirectEndpoint[]>(Json.Options)!;
    }

    internal async Task<bool> TryPreferDirectAsync(IEnumerable<DirectEndpoint> candidates, CancellationToken ct = default,
        bool retryFailedRoutes = false, bool includeWan = true)
    {
        var target = Connection;
        if (target.RelayUrl.Length == 0) return true;
        var groups = routing.Apply(new
        {
            op = "probe", route = NativeRouting.Describe(target), candidates, retry = retryFailedRoutes, wan = includeWan,
            callback = reverseOffer.HasValue && !DirectOnly && AutomaticWan.Enabled(AdminRoot)
        }).Deserialize<ProbeGroup[]>(Json.Options)!;
        foreach (var group in groups)
        {
            WanLatency.Frame("probeStart", group.Index, DateTimeOffset.UnixEpoch);
            var success = await Task.WhenAll(group.Endpoints.Select(Probe)).ConfigureAwait(false);
            ct.ThrowIfCancellationRequested();
            if (!ReferenceEquals(Connection, target)) return false;
            var preferred = routing.Apply(new { op = "result", group.Endpoints, success }).Deserialize<DirectEndpoint>(Json.Options);
            WanLatency.Frame(preferred == null ? "probeMiss" : "probeReady", group.Index, DateTimeOffset.UnixEpoch);
            if (preferred == null) continue;
            ClosePhoneWan();
            Connection = Connection with { DirectHost = preferred.Host, DirectPort = preferred.Port };
            return true;

            async Task<bool> Probe(DirectEndpoint endpoint)
            {
                using var attempt = CancellationTokenSource.CreateLinkedTokenSource(ct);
                attempt.CancelAfter(group.Timeout);
                try
                {
                    await using var stream = await transportFactory(Direct(target, endpoint), attempt.Token).ConfigureAwait(false);
                    var id = Guid.NewGuid().ToString();
                    await Wire.WriteAsync(stream, new Request(id, target.Token, "status", Json.Element(new { }), 5,
                        controllerBinarySha256), attempt.Token).ConfigureAwait(false);
                    var reply = await Wire.ReadAsync<Reply>(stream, attempt.Token).ConfigureAwait(false);
                    return reply.Id == id && reply.Ok;
                }
                catch (Exception) when (!ct.IsCancellationRequested) { return false; }
            }
        }
        return includeWan && ReferenceEquals(Connection, target) && await TryPhoneWanAsync(target, ct).ConfigureAwait(false);
    }

    private async Task RefreshRoutesIfNeededAsync(CancellationToken ct)
    {
        if (DirectOnly || SavedRoutesOnly) return;
        int timeout = routing.Apply(new { op = "refresh", version = Volatile.Read(ref networkVersion),
            route = NativeRouting.Describe(Connection) }).GetInt32();
        if (timeout == 0) return;
        try
        {
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
            deadline.CancelAfter(timeout);
            var nearby = await Discovery.FindAsync(1000, deadline.Token, AdminRoot).ConfigureAwait(false);
            var target = Connection;
            var plan = routing.Apply(new { op = "rebind", route = NativeRouting.Describe(target), target.Fingerprint,
                peers = nearby.Select(p => new { p.Fingerprint, p.Host, p.Port }) });
            if (!ReferenceEquals(target, Connection)) return;
            var ep = plan.GetProperty("endpoint").Deserialize<DirectEndpoint>(Json.Options);
            switch (plan.Str("action"))
            {
                case "primary": Connection = target with { Host = ep!.Host, Port = ep.Port }; return;
                case "direct": Connection = target with { DirectHost = ep!.Host, DirectPort = ep.Port }; return;
                case "probe":
                    if (await TryPreferDirectAsync([ep!], deadline.Token).ConfigureAwait(false)) return;
                    break;
                case "offers": break;
                default: return;
            }
            var candidates = await GetDirectEndpointsAsync(deadline.Token).ConfigureAwait(false);
            await TryPreferDirectAsync(candidates, deadline.Token).ConfigureAwait(false);
        }
        catch (Exception) when (!ct.IsCancellationRequested) { }
        finally { routing.Apply(new { op = "finish" }); }
    }
}
#endif
