#if RD_NATIVE_DESKTOP
using System.Net.Sockets;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class PeerDiscovery
{
    private enum Op { Relay, Local, Rebind, Scan, Resume }
    private delegate int Emit(nint data, nuint length);
    private delegate int Query(Op op, byte[] input, nuint length, Emit emit);
    private delegate int Cancelled();
    private delegate int Sign(nint nonce, nint output, nuint capacity);
    private delegate int Probe(int milliseconds, Cancelled cancelled, Sign sign, Emit emit);
    private static readonly Query Read = NativeFrames.Export<Query>("rd_peer_query");
    private static readonly Probe Find = NativeFrames.Export<Probe>("rd_peer_probe");

    private static string Receive(Func<Emit, int> invoke)
    {
        string? text = null;
        int Copy(nint data, nuint length)
        {
            try { text = Marshal.PtrToStringUTF8(data, checked((int)length)); return 1; }
            catch { return 0; }
        }
        int result = invoke(Copy);
        if (result < 0) throw new SocketException(-result);
        if (result != 1 || text == null) throw new IOException("Invalid device list.");
        return text;
    }

    private static string QueryPeers(Op op, object value)
    {
        var bytes = value as byte[] ?? JsonSerializer.SerializeToUtf8Bytes(value, Json.Options);
        return Receive(emit => Read(op, bytes, (nuint)bytes.Length, emit));
    }

    internal static List<Peer> Relay(byte[] data) =>
        JsonSerializer.Deserialize<List<Peer>>(QueryPeers(Op.Relay, data), Json.Options)!;

    internal static T Resume<T>(object command) =>
        JsonSerializer.Deserialize<T>(QueryPeers(Op.Resume, command), Json.Options)!;

    internal static bool IsLocalPeer(Peer peer, string? localSupportId, string? localFingerprint = null) =>
        QueryPeers(Op.Local, new object?[] { peer, localSupportId, localFingerprint }) == "true";

    internal static Peer? Rebind(Peer previous, IEnumerable<Peer> peers) =>
        JsonSerializer.Deserialize<Peer>(QueryPeers(Op.Rebind, new object[] { previous, peers }), Json.Options);

    internal static Task<List<Peer>> ProbeAsync(int milliseconds, CancellationToken deadline, CancellationToken ct,
        Func<string, byte[]> authorize) => Task.Run(() =>
    {
        if (milliseconds < -1) throw new ArgumentOutOfRangeException(nameof(milliseconds));
        ExceptionDispatchInfo? failure = null;
        int SignChallenge(nint nonce, nint output, nuint capacity)
        {
            try
            {
                var response = authorize(Marshal.PtrToStringUTF8(nonce, 64));
                if ((nuint)response.Length > capacity) throw new IOException("Discovery proof exceeds datagram limits.");
                Marshal.Copy(response, 0, output, response.Length);
                return response.Length;
            }
            catch (Exception ex) { failure = ExceptionDispatchInfo.Capture(ex); return 0; }
        }
        string data = Receive(emit =>
        {
            int result = Find(milliseconds, () => deadline.IsCancellationRequested ? 1 : 0, SignChallenge, emit);
            failure?.Throw();
            return result;
        });
        // Preserve partial LAN replies when only the shared scan deadline elapsed.
        ct.ThrowIfCancellationRequested();
        return JsonSerializer.Deserialize<List<Peer>>(data, Json.Options)!;
    }, ct);

    internal static Task<PeerDiscoveryResult> FindKnownAsync(IEnumerable<string> fingerprints, List<Peer> direct,
        Func<CancellationToken, Task<List<Peer>>> lanDiscovery, Func<CancellationToken, Task<List<Peer>>> relayDiscovery, CancellationToken ct) =>
        ScanAsync(true, fingerprints.ToArray(), direct, lanDiscovery, relayDiscovery, ct);

    public static Task<PeerDiscoveryResult> FindAsync(bool privateInternet,
        Func<CancellationToken, Task<List<Peer>>> lanDiscovery, Func<CancellationToken, Task<List<Peer>>> relayDiscovery, CancellationToken ct = default) =>
        ScanAsync(privateInternet, null, [], lanDiscovery, relayDiscovery, ct);

    private sealed record Step(string Source, int TimeoutMs, List<Peer>? Peers, bool UsedLanFallback);

    private static async Task<PeerDiscoveryResult> ScanAsync(bool privateInternet, string[]? known, List<Peer> direct,
        Func<CancellationToken, Task<List<Peer>>> lanDiscovery, Func<CancellationToken, Task<List<Peer>>> relayDiscovery, CancellationToken ct)
    {
        List<Peer>? lan = null, relay = null;
        bool relayFailed = false;
        while (true)
        {
            ct.ThrowIfCancellationRequested();
            string request = QueryPeers(Op.Scan, new { known, direct, lan, relay, privateInternet, relayFailed });
            var step = JsonSerializer.Deserialize<Step>(request, Json.Options)!;
            if (step.Source == "done") return new(step.Peers!, step.UsedLanFallback);
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            timeout.CancelAfter(step.TimeoutMs);
            async Task Fetch(bool viaRelay)
            {
                try
                {
                    if (viaRelay) relay = await relayDiscovery(timeout.Token).ConfigureAwait(false);
                    else lan = await lanDiscovery(timeout.Token).ConfigureAwait(false);
                }
                catch (Exception) when (!ct.IsCancellationRequested && step.TimeoutMs >= 0)
                {
                    if (viaRelay) { relay = []; relayFailed = true; }
                    else lan = [];
                }
            }
            await (step.Source switch
            {
                "lan" => Fetch(false),
                "relay" => Fetch(true),
                "both" => Task.WhenAll(Fetch(false), Fetch(true)),
                _ => throw new InvalidDataException("Unknown discovery source.")
            }).ConfigureAwait(false);
        }
    }
}
#endif
