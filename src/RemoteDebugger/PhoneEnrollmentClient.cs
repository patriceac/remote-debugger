using System.Buffers.Binary;
using System.Globalization;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class PhoneEnrollmentClient(string root, InternetSettings relay)
{
    internal sealed record Invitation(string Payload, long ExpiresUnix);
    internal sealed record Match(string Name, MobileEnrollmentRequest Phone, string Challenge, long ExpiresUnix, bool ControllerPairing = false)
    {
        public string Digits
        {
            get
            {
#if RD_NATIVE_DESKTOP
                return MobileController.Query<string>(new { op = "digits", Phone.PublicKey, Phone.EncryptionKey, Challenge });
#else
                var input = Encoding.UTF8.GetBytes($"RD.Pair.1|{Phone.PublicKey}|{Phone.EncryptionKey}|{Challenge}");
                uint number = BinaryPrimitives.ReadUInt32BigEndian(SHA256.HashData(input));
                return (number % 10000).ToString("D4", CultureInfo.InvariantCulture);
#endif
            }
        }
    }

    private static readonly HttpClient Http = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(10), MaxResponseContentBufferSize = 16384 };
    private static string Name => Environment.MachineName;
    internal static string NewSecret() => Convert.ToHexString(RandomNumberGenerator.GetBytes(32));

    internal async Task<Invitation> InviteAsync(string secret, CancellationToken ct)
    {
        var result = await PostAsync("invite", new { secret, name = Name }, ct);
        return new("RDPAIR1:" + Token(result), result.Long("expiresUnix"));
    }

    internal async Task<Invitation> InstallerAsync(CancellationToken ct)
    {
        var result = await PostAsync("installer", new { }, ct);
        return new(new Uri(new Uri(relay.RelayUrl), "/install#" + Token(result)).AbsoluteUri, result.Long("expiresUnix"));
    }

    private static string Token(JsonElement result)
    {
#if RD_NATIVE_DESKTOP
        return NativeMobileIdentity.Response<string>(new { op = "token", result });
#else
        string token = result.Str("token");
        if (!PairingExchange.ValidHash(token) || result.Long("expiresUnix") <= DateTimeOffset.UtcNow.ToUnixTimeSeconds())
            throw new InvalidDataException();
        return token;
#endif
    }

    internal async Task ClaimAsync(string secret, string code, CancellationToken ct)
    {
#if RD_NATIVE_DESKTOP
        if (!MobileController.Query<bool>(new { op = "claim", code })) throw new ArgumentException(nameof(code));
#else
        if (code.Length != 6 || !code.All(char.IsAsciiDigit)) throw new ArgumentException(nameof(code));
#endif
        CheckOk(await PostAsync("claim", new { secret, name = Name, code }, ct));
    }

    internal async Task<Match?> PollAsync(string secret, CancellationToken ct)
    {
        var result = await PostAsync("poll", new { secret }, ct);
#if RD_NATIVE_DESKTOP
        return NativeMobileIdentity.Response<Match?>(new { op = "poll", result });
#else
        if (result.Str("state") == "waiting") return null;
        var phone = new MobileEnrollmentRequest(result.Str("publicKey"), result.Str("encryptionKey"));
        string challenge = result.Str("challenge"), name = result.Str("name");
        if (result.Str("state") != "matched" || !PairingExchange.ValidHash(challenge) ||
            string.IsNullOrWhiteSpace(name) || name.Length > 64 ||
            name.Any(c => char.IsControl(c) || c is '\u2028' or '\u2029' or >= '\u202a' and <= '\u202e' or >= '\u2066' and <= '\u2069') ||
            phone.PublicKey.Length != 124 || phone.EncryptionKey.Length != 124 || phone.PublicKey == phone.EncryptionKey)
            throw new InvalidDataException();
        return new(name, phone, challenge, result.Long("expiresUnix"),
            result.TryGetProperty("controllerPairing", out var capable) && capable.ValueKind == JsonValueKind.True);
#endif
    }

    internal async Task ApproveAsync(string secret, Match match, bool controller, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        var now = DateTimeOffset.UtcNow;
#if RD_NATIVE_DESKTOP
        if (!MobileController.Query<bool>(new { op = "approve", match.ExpiresUnix, match.ControllerPairing,
                controller, now = now.ToUnixTimeSeconds() }))
#else
        if (match.ExpiresUnix <= now.ToUnixTimeSeconds() || controller && !match.ControllerPairing)
#endif
            throw new InvalidOperationException();
        var envelope = new UpdateAdminStore(root).EnrollMobile(match.Phone, relay, now, receiveOnly: !controller);
        var result = await PostAsync("approve", new
        {
            secret, match.Challenge, envelope, controller,
            controllerExpiresUnix = controller ? now.Add(MobileController.Lifetime).ToUnixTimeSeconds() : 0
        }, ct);
        CheckOk(result, controller);
    }

    internal async Task CancelAsync(string secret)
    {
        try { await PostAsync("cancel", new { secret }, CancellationToken.None).ConfigureAwait(false); }
        catch (Exception ex) when (ex is HttpRequestException or OperationCanceledException) { /* Invitations also expire on the relay. */ }
    }

    private static void CheckOk(JsonElement result, bool controller = false)
    {
#if RD_NATIVE_DESKTOP
        if (!NativeMobileIdentity.Response<bool>(new { op = "confirm", result, controller })) throw new InvalidDataException();
#else
        if (!result.TryGetProperty("ok", out var ok) || ok.ValueKind != JsonValueKind.True) throw new InvalidDataException();
        if (controller && (!result.TryGetProperty("controller", out var approved) || approved.ValueKind != JsonValueKind.True))
            throw new InvalidDataException();
#endif
    }

    private async Task<JsonElement> PostAsync(string action, object data, CancellationToken ct)
    {
        byte[] body = JsonSerializer.SerializeToUtf8Bytes(data, Json.Options);
        string path = "/v1/pair/" + action;
        if (action != "cancel") path += "?sha256=" + Convert.ToHexString(SHA256.HashData(body));
        using var request = new HttpRequestMessage(HttpMethod.Post, new Uri(new Uri(relay.RelayUrl), path))
            { Content = new ByteArrayContent(body) };
        request.Content.Headers.ContentType = new MediaTypeHeaderValue("application/json");
        if (action != "cancel")
        {
            DeviceProof.Authorize(request, body, root, relay);
        }
        using var response = await Http.SendAsync(request, ct).ConfigureAwait(false);
        response.EnsureSuccessStatusCode();
        if (action == "cancel") return default;
        return JsonSerializer.Deserialize<JsonElement>(await response.Content.ReadAsByteArrayAsync(ct).ConfigureAwait(false));
    }
}
