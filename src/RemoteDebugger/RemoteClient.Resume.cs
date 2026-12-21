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

    internal async Task<bool> TryResumeSavedConnectionAsync(CancellationToken ct)
    {
        if (Connection.RelayUrl.Length == 0 || !PairingExchange.ValidHash(Connection.Fingerprint)) return false;
        Connection? saved;
        try { saved = JsonSerializer.Deserialize<Connection>(Vault.Read(Path.Combine(AdminRoot, "controller.connection")), Json.Options); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException or JsonException) { return false; }
        if (saved == null || !PairingExchange.ValidHash(saved.Fingerprint) ||
            !Safety.Equal(saved.Fingerprint.ToUpperInvariant(), Connection.Fingerprint.ToUpperInvariant()) || !PairingExchange.ValidHash(saved.Token)) return false;
        // Android creates a new invitation and an empty grant on each receiver start.
        if (Connection.IsAndroid && !string.Equals(saved.Host, Connection.Host, StringComparison.OrdinalIgnoreCase)) return false;

        // A paired agent closes its pairing gate. Reuse its still-valid grant
        // instead of starting another exchange against that closed gate.
        Connection target = Connection;
        bool resumed = false;
        Connection = target with { Token = saved.Token, Platform = saved.Platform };
        if (target.DirectHost.Length == 0 && IsLanAddress(saved.DirectHost) && saved.DirectPort is > 0 and < 65536)
            Connection = Connection with { DirectHost = saved.DirectHost, DirectPort = saved.DirectPort };
        try
        {
            Reply reply = await CallAsync("session.heartbeat", ct: ct, seconds: 10).ConfigureAwait(false);
            if (reply.Error == "access_denied") return false;
            var heartbeat = Require(reply);
            resumed = heartbeat.TryGetProperty("session", out var session) &&
                session.TryGetProperty("connected", out var connected) && connected.ValueKind == JsonValueKind.True;
            return resumed;
        }
        finally { if (!resumed) Connection = target; }
    }

    internal Task PreferDirectAtSessionStartAsync(CancellationToken ct) =>
        PreferDirectAsync(TimeSpan.FromSeconds(15), includeWan: true, ct);

    internal Task RestoreLanAfterUpdateAsync(CancellationToken ct) =>
        RestoringLanAfterUpdate && !SignInDesktopInput
            ? PreferDirectAsync(TimeSpan.FromSeconds(4), includeWan: false, ct)
            : Task.CompletedTask;

    private async Task PreferDirectAsync(TimeSpan timeout, bool includeWan, CancellationToken ct)
    {
        if (Connection.RelayUrl.Length == 0 || IsLanAddress(Connection.DirectHost)) return;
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
