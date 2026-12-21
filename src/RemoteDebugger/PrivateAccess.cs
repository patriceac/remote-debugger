using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class PrivateAccess
{
    private static readonly HttpClient Http = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(4), MaxResponseContentBufferSize = 4096 };
    private static readonly object StateLock = new();

    internal static HttpRequestMessage Request(InternetSettings settings, string fingerprint, bool mobile)
    {
        settings.Validate();
        if (settings.SecurityId.Length == 0 || !PairingExchange.ValidHash(fingerprint))
            throw new ArgumentException("Protected access requires a profile and a receiver identity.");
        var request = new HttpRequestMessage(HttpMethod.Post, new Uri(new Uri(settings.RelayUrl), "/v1/access"))
        {
            Content = new ByteArrayContent(JsonSerializer.SerializeToUtf8Bytes(
                new { fingerprint = fingerprint.ToUpperInvariant(), mobile }, Json.Options))
        };
        request.Content.Headers.ContentType = new MediaTypeHeaderValue("application/json");
        request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", settings.AccessKey);
        request.Headers.CacheControl = new CacheControlHeaderValue { NoStore = true };
        return request;
    }

    internal static async Task<HttpStatusCode> CheckAsync(InternetSettings settings, string fingerprint, bool mobile, CancellationToken ct)
    {
        using var request = Request(settings, fingerprint, mobile);
        using var response = await Http.SendAsync(request, ct).ConfigureAwait(false);
        return response.StatusCode;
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
            if (settings.SecurityId.Length == 0 || !PairingExchange.ValidHash(fingerprint) ||
                !string.Equals(AgentServer.StoredFingerprint(root), fingerprint, StringComparison.OrdinalIgnoreCase) ||
                InternetSettings.Load(root)?.SecurityId != settings.SecurityId) return;
            Vault.Save(Marker(root, settings), Convert.FromHexString(fingerprint));
            RemoteClient.ForgetGrant(root, _ => true);
            new SessionResumeStore(root).Clear();
            new RestartResumeStore(root).Clear();
            File.Delete(Path.Combine(root, "agent.auth"));
        }
    }

    // Called only after the setup passphrase has authenticated this exact profile.
    internal static void Reactivate(string root, InternetSettings settings)
    {
        lock (StateLock)
        {
            if (!IsRemoved(root, settings)) return;
            AgentServer.CreateIdentity(root);
            File.Delete(Path.Combine(root, "internet-invitation.dpapi"));
            File.Delete(Marker(root, settings));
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
