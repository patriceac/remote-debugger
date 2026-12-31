using System.Net;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using Decision = RemoteDebugger.NativePrivateAccess.Action;
using Facts = RemoteDebugger.NativePrivateAccess.Facts;
using Step = RemoteDebugger.NativePrivateAccess.Event;
#endif

namespace RemoteDebugger;

// One short authorization check shared by the streams of a single client.
// Check the pinned receiver even on direct LAN, WAN and reverse connections.
internal sealed class ControllerAccess(Func<InternetSettings, string, bool, CancellationToken, Task<HttpStatusCode>>? check = null)
{
    private readonly SemaphoreSlim gate = new(1, 1);
    private string? authorized;
#if RD_NATIVE_DESKTOP
    private NativePrivateAccess.Lease lease;
#else
    private long validUntil;
    private bool revoked;
#endif

    internal async Task RequireAsync(string root, string fingerprint, CancellationToken ct)
    {
        await gate.WaitAsync(ct).ConfigureAwait(false);
        try
        {
#if RD_NATIVE_DESKTOP
            var decision = lease.Next(Step.Begin, fingerprint == authorized ? Facts.Match : 0);
            if (decision == Decision.Cached) return;
            if (decision != Decision.Profile) throw Denied();
            var settings = InternetSettings.Load(root);
            string? self = null;
            Facts facts = 0;
            if (settings is { SecurityId.Length: > 0 })
            {
                facts = Facts.Protected;
                if (PrivateAccess.IsRemoved(root, settings)) facts |= Facts.Removed;
                else if (PairingExchange.ValidHash(fingerprint) && (self = AgentServer.StoredFingerprint(root)) != null)
                    facts |= Facts.Identified;
            }
            decision = lease.Next(Step.Profile, facts);
            if (decision == Decision.CheckPeer)
            {
                Task<HttpStatusCode> CheckAsync(string id) => check == null
                    ? PrivateAccess.CheckAsync(root, settings!, id, null, ct)
                    : check(settings!, id, false, ct);
                var status = await CheckAsync(fingerprint).ConfigureAwait(false);
                decision = lease.Next(Step.Peer, status: status);
                if (decision == Decision.CheckSelf)
                {
                    var local = await CheckAsync(self!).ConfigureAwait(false);
                    decision = lease.Next(Step.Self, status: local);
                    if (decision == Decision.RemoveSelf) PrivateAccess.MarkRemoved(root, settings!, self!);
                    if (decision == Decision.ForgetPeer)
                        RemoteClient.ForgetGrant(root, saved => saved.Fingerprint.Equals(fingerprint, StringComparison.OrdinalIgnoreCase));
                }
            }
            if (decision == Decision.Unavailable) throw new IOException(UiText.InternetUnavailable);
            if (decision != Decision.Allow) throw Denied();
            authorized = fingerprint;
#else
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
#endif
        }
        finally { gate.Release(); }
    }

    private static RemoteOperationException Denied() => new("access_denied", UiText.Get("ConnectionAccessDenied"));
}
