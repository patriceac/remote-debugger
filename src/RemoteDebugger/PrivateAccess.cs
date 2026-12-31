using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class PrivateAccess
{
    private static readonly HttpClient Http = RdHttp.Create(TimeSpan.FromSeconds(4), 4096);
    private static readonly object StateLock = new();

#if RD_NATIVE_DESKTOP
    private static string? MobileHash(string? key) => key == null ? null : MobileController.KeyHash(key);

    private static HttpRequestMessage Post(string root, InternetSettings settings, object command) =>
        NativePrivateAccess.Get<NativePrivateAccess.Request>(command) is { } plan
            ? Post(root, settings, plan.Path, plan.Payload, plan.Controller)
            : throw new UnauthorizedAccessException();
#endif

    private static HttpRequestMessage Post(string root, InternetSettings settings, string path, object payload, bool controller)
    {
        settings.Validate();
        var body = JsonSerializer.SerializeToUtf8Bytes(payload, Json.Options);
        var request = new HttpRequestMessage(HttpMethod.Post, new Uri(new Uri(settings.RelayUrl), path))
        {
            Content = new ByteArrayContent(body)
        };
        request.Content.Headers.ContentType = new MediaTypeHeaderValue("application/json");
        DeviceProof.Authorize(request, body, root, controller ? settings : null);
        request.Headers.CacheControl = new CacheControlHeaderValue { NoStore = true };
        return request;
    }

    internal static HttpRequestMessage Request(string root, InternetSettings settings, string fingerprint, string? mobileKey,
        string? controllerFingerprint = null)
    {
#if RD_NATIVE_DESKTOP
        var plan = NativePrivateAccess.Get<NativePrivateAccess.Request>(new
        {
            kind = "access", fingerprint, local = AgentServer.StoredFingerprint(root),
            controller = controllerFingerprint, mobileHash = MobileHash(mobileKey)
        }) ?? throw new ArgumentException("Protected access requires a receiver identity.");
        return Post(root, settings, plan.Path, plan.Payload, plan.Controller);
#else
        if (!PairingExchange.ValidHash(fingerprint) || (controllerFingerprint != null && !PairingExchange.ValidHash(controllerFingerprint)))
            throw new ArgumentException("Protected access requires a receiver identity.");
        fingerprint = fingerprint.ToUpperInvariant();
        object payload = mobileKey != null
            ? new { fingerprint, mobile = true, controllerFingerprint, controllerKeySha256 = MobileController.KeyHash(mobileKey) }
            : controllerFingerprint == null ? new { fingerprint, mobile = false } : new { fingerprint, mobile = false, controllerFingerprint };
        return Post(root, settings, "/v1/access", payload, fingerprint != AgentServer.StoredFingerprint(root));
#endif
    }

    internal static async Task<HttpStatusCode> CheckAsync(string root, InternetSettings settings, string fingerprint, string? mobileKey,
        CancellationToken ct, string? controllerFingerprint = null)
    {
        using var request = Request(root, settings, fingerprint, mobileKey, controllerFingerprint);
        using var response = await Http.SendAsync(request, ct).ConfigureAwait(false);
        return response.StatusCode;
    }

    internal static async Task<string?> GrantAsync(string root, string fingerprint, CancellationToken ct)
    {
        var settings = InternetSettings.Load(root);
        if (settings == null) return null;
#if RD_NATIVE_DESKTOP
        using var request = Post(root, settings, new { kind = "grant", fingerprint, removed = IsRemoved(root, settings) });
#else
        if (!PairingExchange.ValidHash(fingerprint) || IsRemoved(root, settings)) throw new UnauthorizedAccessException();
        using var request = Post(root, settings, "/v1/grant", new { fingerprint = fingerprint.ToUpperInvariant() }, true);
#endif
        return await ExchangeAsync(request, "ticket", ct).ConfigureAwait(false);
    }

    internal static async Task<string?> DiscoveryTicketAsync(string root, CancellationToken ct)
    {
        var settings = InternetSettings.Load(root);
        if (settings == null) return null;
#if RD_NATIVE_DESKTOP
        using var request = Post(root, settings, new { kind = "discover" });
#else
        using var request = Post(root, settings, "/v1/discover", new { }, true);
#endif
        return await ExchangeAsync(request, "ticket", ct).ConfigureAwait(false);
    }

    internal static async Task<bool> DiscoveryAllowedAsync(string root, InternetSettings settings, string fingerprint,
        string? mobileKey, string discovery, CancellationToken ct)
    {
        if (!PairingExchange.ValidHash(discovery)) return false;
        try
        {
#if RD_NATIVE_DESKTOP
            var plan = NativePrivateAccess.Get<NativePrivateAccess.Request>(new
            {
                kind = "discovery", fingerprint, ticket = discovery, mobileHash = MobileHash(mobileKey)
            });
            if (plan == null) return false;
            using var request = Post(root, settings, plan.Path, plan.Payload, plan.Controller);
#else
            using var request = Post(root, settings, "/v1/access", mobileKey == null
                ? new { fingerprint, mobile = false, discovery }
                : new { fingerprint, mobile = true, discovery, controllerKeySha256 = MobileController.KeyHash(mobileKey) }, false);
#endif
            using var response = await Http.SendAsync(request, ct).ConfigureAwait(false);
            return response.StatusCode == HttpStatusCode.NoContent;
        }
        catch (Exception ex) when (ex is HttpRequestException or OperationCanceledException or IOException)
        {
            ct.ThrowIfCancellationRequested();
            return false;
        }
    }

    internal static async Task<string> AcceptAsync(string root, InternetSettings settings, string ticket, string? mobileKey, CancellationToken ct)
    {
#if RD_NATIVE_DESKTOP
        using var request = Post(root, settings, new
        {
            kind = "accept", ticket, removed = IsRemoved(root, settings), mobileHash = MobileHash(mobileKey)
        });
#else
        if (!PairingExchange.ValidHash(ticket) || IsRemoved(root, settings)) throw new UnauthorizedAccessException();
        using var request = Post(root, settings, "/v1/accept", mobileKey == null
            ? new { ticket, mobile = false }
            : new { ticket, mobile = true, controllerKeySha256 = MobileController.KeyHash(mobileKey) }, false);
#endif
        return await ExchangeAsync(request, "controllerFingerprint", ct).ConfigureAwait(false);
    }

    private static async Task<string> ExchangeAsync(HttpRequestMessage request, string field, CancellationToken ct)
    {
        using var response = await Http.SendAsync(request, ct).ConfigureAwait(false);
        if (response.StatusCode != HttpStatusCode.OK) throw new UnauthorizedAccessException(UiText.Get("ConnectionAccessDenied"));
        using var payload = JsonDocument.Parse(await response.Content.ReadAsByteArrayAsync(ct).ConfigureAwait(false));
#if RD_NATIVE_DESKTOP
        return NativePrivateAccess.Get<string>(new { kind = "response", field, payload = payload.RootElement })
            ?? throw new IOException("Invalid authorization response.");
#else
        string result = payload.RootElement.Str(field);
        if (!PairingExchange.ValidHash(result)) throw new IOException("Invalid authorization response.");
        return result;
#endif
    }

    private static string Marker(string root, InternetSettings settings) =>
        Path.Combine(root, $"removed-{Guid.ParseExact(settings.SecurityId, "N"):N}.dpapi");

    internal static bool IsRemoved(string root, InternetSettings settings) =>
        settings.SecurityId.Length > 0 && File.Exists(Marker(root, settings));

    internal static void MarkRemoved(string root, InternetSettings settings, string fingerprint)
    {
        lock (StateLock)
        {
            // A delayed response for an old certificate must not disable its replacement.
#if RD_NATIVE_DESKTOP
            if (!NativePrivateAccess.Get<bool>(new
            {
                kind = "removal", profile = settings.SecurityId, current = InternetSettings.Load(root)?.SecurityId,
                fingerprint, stored = AgentServer.StoredFingerprint(root)
            })) return;
#else
            if (settings.SecurityId.Length == 0 || !PairingExchange.ValidHash(fingerprint) ||
                !string.Equals(AgentServer.StoredFingerprint(root), fingerprint, StringComparison.OrdinalIgnoreCase) ||
                InternetSettings.Load(root)?.SecurityId != settings.SecurityId) return;
#endif
            Vault.Save(Marker(root, settings), Convert.FromHexString(fingerprint));
            RemoteClient.ForgetGrant(root, _ => true);
            new SessionResumeStore(root).Clear();
            new RestartResumeStore(root).Clear();
            File.Delete(Path.Combine(root, "agent.auth"));
        }
    }

    // A replacement identity still needs explicit approval by an enrolled controller.
    internal static void Reactivate(string root, InternetSettings settings)
    {
        lock (StateLock)
        {
            if (!IsRemoved(root, settings)) return;
#if RD_NATIVE_DESKTOP
            UpdateAdminProof.Query(10, new { root = Path.GetFullPath(root), settings.SecurityId });
#else
            AgentServer.CreateIdentity(root);
            File.Delete(Path.Combine(root, "internet-invitation.dpapi"));
            File.Delete(Marker(root, settings));
#endif
        }
    }

    // The broker receives the new, already unlocked desktop certificate separately.
    internal static void AcceptReplacement(string root, InternetSettings settings)
    {
        if (IsRemoved(root, settings) && AgentServer.StoredFingerprint(root) is { } current &&
            !Safety.Equal(current, Convert.ToHexString(Vault.Read(Marker(root, settings)))))
            File.Delete(Marker(root, settings));
    }
}
