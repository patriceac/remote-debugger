using System.Net;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// One short authorization check shared by the streams of a single client.
// Check the pinned receiver even on direct LAN, WAN and reverse connections.
internal sealed class ControllerAccess(Func<InternetSettings, string, bool, CancellationToken, Task<HttpStatusCode>>? check = null)
{
    private readonly SemaphoreSlim gate = new(1, 1);
    private long validUntil;
    private string? authorized;
    private bool revoked;

    internal async Task RequireAsync(string root, string fingerprint, CancellationToken ct)
    {
        await gate.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            if (revoked) throw Denied();
            if (fingerprint == authorized && Environment.TickCount64 < validUntil) return;
            var settings = InternetSettings.Load(root);
            if (settings is { SecurityId.Length: > 0 })
            {
                if (PrivateAccess.IsRemoved(root, settings) || !PairingExchange.ValidHash(fingerprint)) throw Denied();
                var self = AgentServer.StoredFingerprint(root) ?? throw Denied();
                // A signed receiver lookup checks both memberships. Only 410 needs disambiguation.
                Task<HttpStatusCode> CheckAsync(string id) => check == null
                    ? PrivateAccess.CheckAsync(root, settings, id, null, ct)
                    : check(settings, id, false, ct);
                var status = await CheckAsync(fingerprint).ConfigureAwait(false);
                if (status == HttpStatusCode.Gone)
                {
                    revoked = true;
                    var local = await CheckAsync(self).ConfigureAwait(false);
                    if (local == HttpStatusCode.Gone) PrivateAccess.MarkRemoved(root, settings, self);
                    else if (local == HttpStatusCode.NoContent)
                        RemoteClient.ForgetGrant(root, saved => saved.Fingerprint.Equals(fingerprint, StringComparison.OrdinalIgnoreCase));
                    throw Denied();
                }
                if (status == HttpStatusCode.Forbidden) throw Denied();
                if (status != HttpStatusCode.NoContent) throw new IOException(UiText.InternetUnavailable);
            }
            authorized = fingerprint;
            validUntil = Environment.TickCount64 + 10_000;
        }
        finally { gate.Release(); }
    }

    private static RemoteOperationException Denied() => new("access_denied", UiText.Get("ConnectionAccessDenied"));
}
