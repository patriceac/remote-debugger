using System.Collections.Concurrent;
using System.Net;
using System.Net.NetworkInformation;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using Wire = RemoteDebugger.NativeRpc;
#endif

namespace RemoteDebugger;

public sealed partial class RemoteClient
{
    private readonly bool discoverRoutes;
#if RD_NATIVE_DESKTOP
    private readonly NativeRouting routing = new();
    private int DiscoveredVersion { init => routing.Apply(new { op = "discovered", version = value }); }
#else
    private readonly ConcurrentDictionary<string, DateTimeOffset> failedRoutes = new();
    private readonly SemaphoreSlim routeProbe = new(1, 1);
    private DateTimeOffset nextRouteProbe;
    private int phoneWanFailures;
    private int observedNetworkVersion;
#endif
    private static int networkVersion;
    private (IPAddress Phone, string Controller)? reverseOffer;
    public string ActiveRoute { get; private set; } = "";
    internal Action<RemoteClient, string, Exception>? RouteFailed { get; set; }
    internal bool DirectOnly { get; init; }
    internal bool SavedRoutesOnly { get; set; }

    internal static RemoteClient ForDiscoveredPeer(Peer peer, string root, bool directOnly = false) => new(
        directOnly ? InternetSettings.Target(peer, root) with { WanEndpoint = DeviceWanAddress.Load(root, peer.Fingerprint) }
            : InternetSettings.Target(peer, root))
    {
        AdminRoot = root,
        DirectOnly = directOnly,
        // The caller just ran LAN/relay discovery. Network changes still invalidate it immediately.
#if RD_NATIVE_DESKTOP
        DiscoveredVersion = Volatile.Read(ref networkVersion)
#else
        nextRouteProbe = DateTimeOffset.UtcNow.AddMinutes(1),
        observedNetworkVersion = Volatile.Read(ref networkVersion)
#endif
    };

    static RemoteClient() => NetworkChange.NetworkAddressChanged += (_, _) => Interlocked.Increment(ref networkVersion);

    internal static bool IsLanAddress(string host)
    {
        if (!IPAddress.TryParse(host, out var address)) return false;
        if (IPAddress.IsLoopback(address)) return true;
#if RD_NATIVE_DESKTOP
        return NativeNetwork.IsLanAddress(address);
#else
        byte[] candidate = address.GetAddressBytes();
        return NetworkInterface.GetAllNetworkInterfaces().Where(nic => nic.OperationalStatus == OperationalStatus.Up)
            .SelectMany(nic => nic.GetIPProperties().UnicastAddresses)
            .Any(local =>
            {
                byte[] ip = local.Address.GetAddressBytes();
                if (ip.Length != candidate.Length) return false;
                int bits = local.PrefixLength;
                for (int i = 0; i < ip.Length; i++, bits -= 8)
                {
                    int mask = bits >= 8 ? 255 : bits <= 0 ? 0 : 255 << (8 - bits);
                    if ((ip[i] & mask) != (candidate[i] & mask)) return false;
                }
                return true;
            });
#endif
    }

    internal static string DirectRouteName(string host) => IsLanAddress(host) ? "Direct LAN" : "Direct WAN";

#if !RD_NATIVE_DESKTOP
    internal static (IPAddress Phone, string Controller)? ReadPhoneOffer(JsonElement data)
    {
        if (data.TryGetProperty("reverse", out var offer) && offer.ValueKind == JsonValueKind.Object &&
            IPAddress.TryParse(offer.Str("host"), out var phone) && AutomaticWan.IsPublic(phone) &&
            IPAddress.TryParse(offer.Str("controller"), out var controller) && AutomaticWan.IsPublic(controller) &&
            !phone.Equals(controller)) return (phone, controller.ToString());
        return null;
    }
#endif

    internal void ClosePhoneWan()
    {
        reverseOffer = null;
        if (Connection.PhoneWan is not { } current) return;
        current.Dispose();
        Connection = Connection with { PhoneWan = null };
    }

    internal bool ResetLostPhoneWan()
    {
        if (heartbeatRoute?.PhoneWan == null) return false;
        heartbeatRoute = null;
        ClosePhoneWan();
#if RD_NATIVE_DESKTOP
        routing.Apply(new { op = "lost" });
#else
        nextRouteProbe = DateTimeOffset.MinValue;
#endif
        return true;
    }

    private async Task<bool> TryPhoneWanAsync(Connection target, CancellationToken ct)
    {
        if (!target.IsAndroid || DirectOnly || !AutomaticWan.Enabled(AdminRoot)) return false;
        if (target.PhoneWan?.Active == true) return true;
        if (reverseOffer is not { } offer || target.Token.Length == 0) return false;
        ClosePhoneWan();
        WanLatency.Frame("callbackStart", -1, DateTimeOffset.UnixEpoch);
        var link = new PhoneWan(offer.Phone, offer.Controller);
        async Task RequestCallback(Stream? channel, string ticket, int port, CancellationToken deadline)
        {
            WanLatency.Frame("callbackRequest", channel == null ? 0 : 1, DateTimeOffset.UnixEpoch);
            // Only the first socket needs the relay. The rest are requested over pinned direct TLS.
            await using var bootstrap = channel == null
                ? await transportFactory(target with { DirectHost = "", DirectPort = 0 }, deadline).ConfigureAwait(false) : null;
            var stream = channel ?? bootstrap!;
            var id = Guid.NewGuid().ToString("N");
            await Wire.WriteAsync(stream, new Request(id, target.Token, "connection.reverse",
                Json.Element(new { ticket, port }), 5, controllerBinarySha256), deadline).ConfigureAwait(false);
            var reply = await Wire.ReadAsync<Reply>(stream, deadline).ConfigureAwait(false);
            if (reply.Id != id || !Require(reply).TryGetProperty("ready", out var ready) || ready.ValueKind != JsonValueKind.True)
                throw new IOException("Phone did not confirm the direct connection.");
        }
        if (!await link.StartAsync(RequestCallback, (raw, deadline) =>
            OpenAuthenticatedTransportOnceAsync(target, AdminRoot, deadline, raw), ct).ConfigureAwait(false))
        {
            WanLatency.Frame("callbackFailed", -1, DateTimeOffset.UnixEpoch);
#if RD_NATIVE_DESKTOP
            routing.Apply(new { op = "phone", ok = false });
#else
            nextRouteProbe = DateTimeOffset.UtcNow.AddSeconds(AutomaticWan.RetrySeconds(++phoneWanFailures));
#endif
            return false;
        }
#if RD_NATIVE_DESKTOP
        routing.Apply(new { op = "phone", ok = true });
#else
        phoneWanFailures = 0;
#endif
        if (ct.IsCancellationRequested || target.Token != Connection.Token || !AutomaticWan.Enabled(AdminRoot))
        {
            link.Dispose();
            return false;
        }
        Connection = Connection with { PhoneWan = link, DirectHost = "", DirectPort = 0 };
        WanLatency.Frame("callbackReady", 0, DateTimeOffset.UnixEpoch);
        return true;
    }

#if !RD_NATIVE_DESKTOP
    private bool CoolingDown(DirectEndpoint endpoint) => failedRoutes.TryGetValue($"{endpoint.Host}:{endpoint.Port}", out var until) && until > DateTimeOffset.UtcNow;
    private void CoolDown(string host, int port) => failedRoutes[$"{host}:{port}"] = DateTimeOffset.UtcNow.AddMinutes(2);

    internal static IEnumerable<DirectEndpoint> PreferredDirectEndpoints(Connection route)
    {
        if (route.DirectHost.Length > 0 && IsLanAddress(route.DirectHost))
            yield return new(route.DirectHost, route.DirectPort);
        if (route.WanEndpoint is { } wan && (wan.Host != route.DirectHost || wan.Port != route.DirectPort || !IsLanAddress(route.DirectHost)))
            yield return wan;
        if (route.TemporaryWan is { } mapped && mapped != route.WanEndpoint) yield return mapped;
    }
#endif

    internal Task<Stream> OpenTransportAsync(CancellationToken ct) => OpenTransportAsync(ct, null);

    private async Task<Stream> OpenViewerTransportAsync(CancellationToken ct, Action<string>? screen = null)
    {
        var target = Connection;
        if (DirectOnly || target.IsAndroid || target.RelayUrl.Length == 0 || !WanLatency.MeasureRelay(target.Fingerprint))
            return await OpenTransportAsync(ct, screen).ConfigureAwait(false);

        RequireController();
        var stream = await transportFactory(target with { DirectHost = "", DirectPort = 0 }, ct).ConfigureAwait(false);
        ActiveRoute = "Relay";
        screen?.Invoke("Relay");
        WanLatency.Frame(screen == null ? "inputRelay" : "screenRelay", -1, DateTimeOffset.UnixEpoch);
        return stream;
    }

#if !RD_NATIVE_DESKTOP
    private async Task<Stream> OpenTransportAsync(CancellationToken ct, Action<string>? selectedRoute)
    {
        RequireController();
        if (DirectOnly)
        {
            var directRoute = Connection;
            var first = directRoute.DirectHost.Length > 0 ? new DirectEndpoint(directRoute.DirectHost, directRoute.DirectPort)
                : directRoute.RelayUrl.Length == 0 && !InternetSettings.IsSupportId(directRoute.Host) ? new DirectEndpoint(directRoute.Host, directRoute.Port) : null;
            Exception? lastError = null;
            foreach (var endpoint in new[] { first, directRoute.WanEndpoint }.OfType<DirectEndpoint>().Distinct())
            {
                using var attempt = CancellationTokenSource.CreateLinkedTokenSource(ct);
                attempt.CancelAfter(TimeSpan.FromSeconds(2));
                try
                {
                    var stream = await transportFactory(directRoute with { Host = endpoint.Host, Port = endpoint.Port,
                        RelayUrl = "", DirectHost = "", DirectPort = 0 }, attempt.Token).ConfigureAwait(false);
                    ActiveRoute = DirectRouteName(endpoint.Host);
                    selectedRoute?.Invoke(ActiveRoute);
                    return stream;
                }
                catch (Exception ex) when (!ct.IsCancellationRequested) { lastError = ex; }
            }
            ct.ThrowIfCancellationRequested();
            throw new IOException("No direct LAN/WAN route is available. The automatic update will retry later.", lastError);
        }
        if (discoverRoutes) await RefreshRoutesIfNeededAsync(ct).ConfigureAwait(false);
        var route = Connection;
        if (route.RelayUrl.Length > 0)
        {
            foreach (var endpoint in PreferredDirectEndpoints(route).Where(endpoint => !CoolingDown(endpoint)))
            {
                using var attempt = CancellationTokenSource.CreateLinkedTokenSource(ct);
                attempt.CancelAfter(TimeSpan.FromSeconds(2));
                try
                {
                    var direct = route with { DirectHost = endpoint.Host, DirectPort = endpoint.Port };
                    var stream = await transportFactory(direct, attempt.Token).ConfigureAwait(false);
                    if (ReferenceEquals(Connection, route)) Connection = direct;
                    string name = DirectRouteName(endpoint.Host);
                    ActiveRoute = name; selectedRoute?.Invoke(name);
                    return stream;
                }
                catch (Exception ex) when (!ct.IsCancellationRequested)
                {
                    CoolDown(endpoint.Host, endpoint.Port);
                    RouteFailed?.Invoke(this, DirectRouteName(endpoint.Host), ex);
                }
            }
            if (route.PhoneWan is { } phone)
            {
                if (phone.Active && AutomaticWan.Enabled(AdminRoot))
                {
                    try
                    {
                        var direct = await phone.OpenAsync(ct).ConfigureAwait(false);
                        WanLatency.Frame("callbackReady", 1, DateTimeOffset.UnixEpoch);
                        ActiveRoute = "Direct WAN";
                        selectedRoute?.Invoke(ActiveRoute);
                        return direct;
                    }
                    catch (Exception ex) when (!ct.IsCancellationRequested) { RouteFailed?.Invoke(this, "Direct WAN", ex); }
                }
                phone.Dispose();
            }
            if (ReferenceEquals(Connection, route)) Connection = route with { DirectHost = "", DirectPort = 0, PhoneWan = null };
            route = route with { DirectHost = "", DirectPort = 0 };
        }
        var transport = await transportFactory(route, ct).ConfigureAwait(false);
        string routeName = route.RelayUrl.Length > 0 ? "Relay" : DirectRouteName(route.Host);
        ActiveRoute = routeName; selectedRoute?.Invoke(routeName);
        return transport;
    }

    private async Task RefreshRoutesIfNeededAsync(CancellationToken ct)
    {
        if (DirectOnly || SavedRoutesOnly) return;
        if (DateTimeOffset.UtcNow < nextRouteProbe && observedNetworkVersion == Volatile.Read(ref networkVersion)) return;
        if (!await routeProbe.WaitAsync(0, ct).ConfigureAwait(false)) return;
        try
        {
            int currentNetworkVersion = Volatile.Read(ref networkVersion);
            bool networkChanged = observedNetworkVersion != currentNetworkVersion;
            observedNetworkVersion = currentNetworkVersion;
            if (networkChanged) failedRoutes.Clear();
            nextRouteProbe = DateTimeOffset.UtcNow.AddMinutes(1);
            if (!networkChanged && (Connection.PhoneWan?.Active == true ||
                Connection.DirectHost.Length > 0 && IsLanAddress(Connection.DirectHost))) return;
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
            deadline.CancelAfter(TimeSpan.FromSeconds(Connection.IsAndroid ? 14 : 5));
            var nearby = await Discovery.FindAsync(1000, deadline.Token, AdminRoot).ConfigureAwait(false);
            var peer = nearby.FirstOrDefault(p => string.Equals(p.Fingerprint, Connection.Fingerprint, StringComparison.OrdinalIgnoreCase));
            if (peer != null)
            {
                if (Connection.RelayUrl.Length == 0) Connection = Connection with { Host = peer.Host, Port = peer.Port };
                else if (Connection.Token.Length == 0) { Connection = Connection with { DirectHost = peer.Host, DirectPort = peer.Port }; return; }
                else if (await TryPreferDirectAsync([new(peer.Host, peer.Port)], deadline.Token).ConfigureAwait(false)) return;
            }
            if (Connection.RelayUrl.Length > 0 && Connection.Token.Length > 0)
                await TryPreferDirectAsync(await GetDirectEndpointsAsync(deadline.Token).ConfigureAwait(false), deadline.Token).ConfigureAwait(false);
        }
        catch (Exception) when (!ct.IsCancellationRequested) { }
        finally { routeProbe.Release(); }
    }
#endif
}
