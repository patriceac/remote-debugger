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
                await CheckAsync(self, true).ConfigureAwait(false);
                await CheckAsync(fingerprint, false).ConfigureAwait(false);

                async Task CheckAsync(string id, bool local)
                {
                    var status = check == null
                        ? await PrivateAccess.CheckAsync(root, settings, id, false, ct).ConfigureAwait(false)
                        : await check(settings, id, false, ct).ConfigureAwait(false);
                    if (status == HttpStatusCode.NoContent) return;
                    if (status == HttpStatusCode.Forbidden) throw Denied();
                    if (status != HttpStatusCode.Gone) throw new IOException(UiText.InternetUnavailable);
                    revoked = true;
                    if (local) PrivateAccess.MarkRemoved(root, settings, id);
                    else RemoteClient.ForgetGrant(root, saved => saved.Fingerprint.Equals(id, StringComparison.OrdinalIgnoreCase));
                    throw Denied();
                }
            }
            authorized = fingerprint;
            validUntil = Environment.TickCount64 + 10_000;
        }
        finally { gate.Release(); }
    }

    private static RemoteOperationException Denied() => new("access_denied", UiText.Get("ConnectionAccessDenied"));
}
