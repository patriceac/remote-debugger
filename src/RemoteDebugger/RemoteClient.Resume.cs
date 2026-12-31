using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class RemoteClient
{
    private static readonly object SavedGrantLock = new();

    internal static void ForgetGrant(string root, Predicate<Connection> matches)
    {
        var path = Path.Combine(root, "controller.connection");
        lock (SavedGrantLock)
        {
            try
            {
                if (File.Exists(path) && matches(Load(path).Connection)) File.Delete(path);
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException or JsonException)
            { System.Diagnostics.Trace.WriteLine(ex.Message); }
        }
    }

#if RD_NATIVE_DESKTOP
    private sealed record ResumePlan(int Seconds, bool SavedLan = false, bool IncludeWan = false);
#endif

    internal async Task<bool> TryResumeSavedConnectionAsync(CancellationToken ct)
    {
#if RD_NATIVE_DESKTOP
        if (!PeerDiscovery.Resume<bool>(new { op = "read", relay = Connection.RelayUrl.Length != 0, Connection.Fingerprint })) return false;
#else
        if (Connection.RelayUrl.Length == 0 || !PairingExchange.ValidHash(Connection.Fingerprint)) return false;
#endif
        Connection? saved;
        try { saved = JsonSerializer.Deserialize<Connection>(Vault.Read(Path.Combine(AdminRoot, "controller.connection")), Json.Options); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException or JsonException) { return false; }
#if RD_NATIVE_DESKTOP
        if (saved == null) return false;
        var plan = PeerDiscovery.Resume<ResumePlan?>(new
        {
            op = "grant",
            pin = PairingExchange.ValidHash(saved.Fingerprint) && Safety.Equal(saved.Fingerprint.ToUpperInvariant(), Connection.Fingerprint.ToUpperInvariant()),
            tokenValid = PairingExchange.ValidHash(saved.Token), leased = !string.IsNullOrEmpty(saved.NativeLease),
            android = Connection.IsAndroid, sameHost = string.Equals(saved.Host, Connection.Host, StringComparison.OrdinalIgnoreCase),
            direct = Connection.DirectHost.Length != 0, savedLan = IsLanAddress(saved.DirectHost), port = saved.DirectPort
        });
        if (plan == null) return false;
        int seconds = plan.Seconds;
        bool useSavedLan = plan.SavedLan;
#else
        if (saved == null || !PairingExchange.ValidHash(saved.Fingerprint) ||
            !Safety.Equal(saved.Fingerprint.ToUpperInvariant(), Connection.Fingerprint.ToUpperInvariant()) || !PairingExchange.ValidHash(saved.Token)) return false;
        // Android creates a new invitation and an empty grant on each receiver start.
        if (Connection.IsAndroid && !string.Equals(saved.Host, Connection.Host, StringComparison.OrdinalIgnoreCase)) return false;
        const int seconds = 10;
        bool useSavedLan = Connection.DirectHost.Length == 0 && IsLanAddress(saved.DirectHost) && saved.DirectPort is > 0 and < 65536;
#endif

        // A paired agent closes its pairing gate. Reuse its still-valid grant
        // instead of starting another exchange against that closed gate.
        Connection target = Connection;
        bool resumed = false;
        Connection = target with { Token = saved.Token, Platform = saved.Platform };
        if (useSavedLan)
            Connection = Connection with { DirectHost = saved.DirectHost, DirectPort = saved.DirectPort };
        try
        {
            Reply reply = await CallAsync("session.heartbeat", ct: ct, seconds: seconds).ConfigureAwait(false);
#if RD_NATIVE_DESKTOP
            bool? accepted = PeerDiscovery.Resume<bool?>(new { op = "heartbeat", reply.Ok, reply.Error, reply.Data });
            if (!accepted.HasValue) Require(reply);
            resumed = accepted == true;
#else
            if (reply.Error == "access_denied") return false;
            var heartbeat = Require(reply);
            resumed = heartbeat.TryGetProperty("session", out var session) &&
                session.TryGetProperty("connected", out var connected) && connected.ValueKind == JsonValueKind.True;
#endif
            return resumed;
        }
        finally { if (!resumed) Connection = target; }
    }

#if RD_NATIVE_DESKTOP
    internal Task PreferDirectAtSessionStartAsync(CancellationToken ct) => PreferDirectAsync(false, ct);
    internal Task RestoreLanAfterUpdateAsync(CancellationToken ct) => PreferDirectAsync(true, ct);

    private async Task PreferDirectAsync(bool afterUpdate, CancellationToken ct)
    {
        var plan = PeerDiscovery.Resume<ResumePlan?>(new
        {
            op = "prefer", relay = Connection.RelayUrl.Length != 0, lan = IsLanAddress(Connection.DirectHost),
            afterUpdate, restoring = RestoringLanAfterUpdate, signIn = SignInDesktopInput
        });
        if (plan == null) return;
        var timeout = TimeSpan.FromSeconds(plan.Seconds);
        bool includeWan = plan.IncludeWan;
#else
    internal Task PreferDirectAtSessionStartAsync(CancellationToken ct) =>
        PreferDirectAsync(TimeSpan.FromSeconds(15), includeWan: true, ct);

    internal Task RestoreLanAfterUpdateAsync(CancellationToken ct) =>
        RestoringLanAfterUpdate && !SignInDesktopInput
            ? PreferDirectAsync(TimeSpan.FromSeconds(4), includeWan: false, ct)
            : Task.CompletedTask;

    private async Task PreferDirectAsync(TimeSpan timeout, bool includeWan, CancellationToken ct)
    {
        if (Connection.RelayUrl.Length == 0 || IsLanAddress(Connection.DirectHost)) return;
#endif
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(timeout);
        try
        {
            // A restart may have cooled down a LAN endpoint that is ready now.
            await TryPreferDirectAsync(await GetDirectEndpointsAsync(deadline.Token, includeWan).ConfigureAwait(false),
                deadline.Token, retryFailedRoutes: true, includeWan: includeWan).ConfigureAwait(false);
        }
        catch (Exception) when (!ct.IsCancellationRequested) { }
    }
}
