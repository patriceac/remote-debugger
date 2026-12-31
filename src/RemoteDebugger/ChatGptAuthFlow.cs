using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Web;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using TcpListener = RemoteDebugger.NativeTcpListener;
#endif

namespace RemoteDebugger;

/// <summary>Sign in with ChatGPT for a locally hosted client. No partner secret or API key.</summary>
internal sealed class ChatGptAuthFlow(HttpClient http)
{
    private const string Issuer = "https://auth.openai.com", Resource = "https://api.openai.com/v1";
    private const string Initial = "dynamic_agent_client", Callback = "/auth/callback?";
    private const string Scope = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

    internal async Task<ChatGptProfile> SignInAsync(string host, ChatGptProfile? previous, Action<Uri> launchBrowser,
        string returnText, CancellationToken token)
    {
        string client = previous?.ClientId ?? Initial;
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
        timeout.CancelAfter(TimeSpan.FromMinutes(10));
        for (int attempt = 0; ; attempt++)
        {
            string state = RandomValue(), nonce = RandomValue(), verifier = RandomValue();
            using var listener = new TcpListener(IPAddress.Loopback, 0) { ExclusiveAddressUse = true };
            listener.Start(4);
            string redirect = $"http://{listener.LocalEndpoint}/auth/callback";
            var query = new Dictionary<string, string>
            {
                ["client_id"] = client, ["ext_agent_host_id"] = host, ["response_type"] = "code",
                ["scope"] = Scope, ["resource"] = Resource, ["redirect_uri"] = redirect, ["state"] = state,
                ["nonce"] = nonce, ["code_challenge_method"] = "S256",
                ["code_challenge"] = Encode(SHA256.HashData(Encoding.ASCII.GetBytes(verifier)))
            };
            if (client == Initial) query["agent_name_hint"] = "Remote Debugger";
            if (previous is { IdToken.Length: > 0 }) query["id_token_hint"] = previous.IdToken;
            if (previous?.Reconsent == true) query["prompt"] = "consent";
            timeout.Token.ThrowIfCancellationRequested();
            launchBrowser(new Uri(Issuer + "/api/accounts/authorize?" +
                string.Join('&', query.Select(pair => pair.Key + "=" + Uri.EscapeDataString(pair.Value)))));
            var grant = await ReceiveAsync(listener, client, state, returnText, timeout.Token);
            listener.Stop();
            client = grant.Client;
            var keys = await RequestAsync("/.well-known/jwks.json", null, timeout.Token);
            var reply = await RequestAsync("/api/accounts/oauth/token", new()
            {
                ["client_id"] = client, ["resource"] = Resource, ["grant_type"] = "authorization_code",
                ["code"] = grant.Code, ["code_verifier"] = verifier, ["redirect_uri"] = redirect
            }, timeout.Token, retryExpiredCode: attempt == 0);
            // Retry an expired authorization code once with the issued client, fresh state, nonce and verifier.
            if (reply.ValueKind == JsonValueKind.Undefined) continue;
            string id = reply.Str("id_token");
            var claims = Verify(id, keys, client, nonce);
            if (previous != null && previous.Subject != claims.Str("sub")) throw new ChatGptException(ChatGptError.SignIn);
            return Credentials(new(client, claims.Str("sub"), claims.Str("email", "ChatGPT"), id), reply);
        }
    }

    private static async Task<(string Client, string Code)> ReceiveAsync(TcpListener listener, string client,
        string state, string returnText, CancellationToken token)
    {
        byte[] buffer = new byte[16384];
        byte[] response = Encoding.UTF8.GetBytes("HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n" +
            "Content-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n" + returnText);
        while (true)
        {
            using var socket = await listener.AcceptTcpClientAsync(token).ConfigureAwait(false);
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(token);
            deadline.CancelAfter(TimeSpan.FromSeconds(3));
            using var stream = socket.GetStream();
            int count = 0;
            try
            {
                while (count < buffer.Length && buffer.AsSpan(0, count).IndexOf("\r\n\r\n"u8) < 0)
                {
                    int read = await stream.ReadAsync(buffer.AsMemory(count), deadline.Token).ConfigureAwait(false);
                    if (read == 0) break;
                    count += read;
                }
                if (buffer.AsSpan(0, count).IndexOf("\r\n\r\n"u8) < 0) continue;
                try { await stream.WriteAsync(response, deadline.Token).ConfigureAwait(false); }
                catch (IOException) { /* A closed browser tab does not invalidate a complete callback. */ }
            }
            catch (IOException) { continue; }
            catch (OperationCanceledException) when (!token.IsCancellationRequested) { continue; }
            string[] line = Encoding.ASCII.GetString(buffer, 0, count).Split("\r\n", 2)[0].Split(' ');
            if (line.Length != 3 || line[0] != "GET" || !line[1].StartsWith(Callback, StringComparison.Ordinal)) continue;
            var query = HttpUtility.ParseQueryString(line[1][Callback.Length..]);
            if (query["state"] != state) continue;
            if (query["error"] == "access_denied") throw new ChatGptException(ChatGptError.Restricted);
            string issued = query["client_id"] ?? client;
            if (query["error"] != null || query["iss"] is not (null or Issuer) || query.GetValues("client_id") is { Length: > 1 } ||
                string.IsNullOrWhiteSpace(issued) || issued == Initial || client != Initial && issued != client ||
                query.GetValues("code") is not [string code] || string.IsNullOrWhiteSpace(code))
                throw new ChatGptException(ChatGptError.SignIn);
            return (issued, code);
        }
    }

    internal async Task<ChatGptProfile> RefreshAsync(ChatGptProfile profile, CancellationToken token)
    {
        if (profile.RefreshToken.Length == 0) throw new ChatGptException(ChatGptError.SignIn);
        var reply = await RequestAsync("/api/accounts/oauth/token", new()
        {
            ["grant_type"] = "refresh_token", ["client_id"] = profile.ClientId,
            ["refresh_token"] = profile.RefreshToken, ["resource"] = Resource
        }, token).ConfigureAwait(false);
        return Credentials(profile, reply);
    }

    private static ChatGptProfile Credentials(ChatGptProfile profile, JsonElement reply)
    {
        var next = profile with
        {
            Scope = reply.Str("scope", profile.Scope), AccessToken = reply.Str("access_token"),
            RefreshToken = reply.Str("refresh_token"), Expires = DateTimeOffset.UtcNow.ToUnixTimeSeconds() + reply.Int("expires_in")
        };
        if (!next.Allowed) return next with { Reconsent = true, AccessToken = "" };
        if (!reply.Str("token_type").Equals("Bearer", StringComparison.OrdinalIgnoreCase) || reply.Int("expires_in") < 1 ||
            string.IsNullOrWhiteSpace(next.AccessToken) || string.IsNullOrWhiteSpace(next.RefreshToken))
            throw new ChatGptException(ChatGptError.SignIn);
        return next with { Reconsent = false };
    }

    private async Task<JsonElement> RequestAsync(string path, Dictionary<string, string>? form, CancellationToken token,
        bool retryExpiredCode = false)
    {
        using var request = new HttpRequestMessage(form == null ? HttpMethod.Get : HttpMethod.Post, Issuer + path);
        if (form != null) request.Content = new FormUrlEncodedContent(form);
        using var response = await http.SendAsync(request, token).ConfigureAwait(false);
        if ((int)response.StatusCode >= 500) throw new ChatGptException(ChatGptError.Unavailable);
        var json = JsonSerializer.Deserialize<JsonElement>(await response.Content.ReadAsByteArrayAsync(token).ConfigureAwait(false));
        if (response.StatusCode == HttpStatusCode.OK) return json;
        string code = json.TryGetProperty("error", out var error) && error.ValueKind == JsonValueKind.Object
            ? error.Str("code") : json.Str("error");
        if (retryExpiredCode && code == "invalid_grant") return default;
        throw new ChatGptException(code switch
        {
            "invalid_grant" or "invalid_client" or "invalid_refresh_token" or "token_expired" or "refresh_token_expired" or
                "refresh_token_invalidated" or "refresh_token_reused" => ChatGptError.SignIn,
            "access_denied" => ChatGptError.Restricted,
            _ => ChatGptError.Unavailable
        });
    }

    internal async Task RevokeAsync(ChatGptProfile profile)
    {
        if (profile.RefreshToken.Length == 0) return;
        for (int attempt = 0; attempt < 2; attempt++)
        {
            using var form = new FormUrlEncodedContent(new Dictionary<string, string>
            {
                ["client_id"] = profile.ClientId, ["token_type_hint"] = "refresh_token", ["token"] = profile.RefreshToken
            });
            try
            {
                using var response = await http.PostAsync(Issuer + "/api/accounts/oauth/revoke", form).ConfigureAwait(false);
                if (response.StatusCode == HttpStatusCode.OK) return;
                if ((int)response.StatusCode < 500) break;
            }
            catch (Exception ex) when (ex is HttpRequestException or OperationCanceledException) { }
            if (attempt == 0) await Task.Delay(500).ConfigureAwait(false);
        }
        throw new ChatGptException(ChatGptError.Unavailable);
    }

    private static JsonElement Verify(string id, JsonElement keys, string client, string nonce)
    {
        if (id.Split('.') is not [string header, string body, string signature]) throw new ChatGptException(ChatGptError.SignIn);
        var jwt = JsonSerializer.Deserialize<JsonElement>(Decode(header));
        string kid = jwt.Str("kid");
        if (jwt.Str("alg") != "RS256" || kid.Length == 0) throw new ChatGptException(ChatGptError.SignIn);
        var key = keys.GetProperty("keys").EnumerateArray().SingleOrDefault(k => k.Str("kid") == kid && k.Str("kty") == "RSA" &&
            k.Str("alg", "RS256") == "RS256" && k.Str("use", "sig") == "sig");
        if (key.ValueKind != JsonValueKind.Object) throw new ChatGptException(ChatGptError.SignIn);
        using var rsa = RSA.Create(new RSAParameters { Modulus = Decode(key.Str("n")), Exponent = Decode(key.Str("e")) });
        if (!rsa.VerifyData(Encoding.ASCII.GetBytes(header + "." + body), Decode(signature), HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1))
            throw new ChatGptException(ChatGptError.SignIn);
        var claims = JsonSerializer.Deserialize<JsonElement>(Decode(body));
        long now = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        if (claims.Str("iss") != Issuer || claims.Str("nonce") != nonce || string.IsNullOrWhiteSpace(claims.Str("sub")) ||
            claims.Long("exp") <= now || claims.Long("nbf") > now || !ValidAudience(claims, client))
            throw new ChatGptException(ChatGptError.SignIn);
        return claims;
    }

    private static bool ValidAudience(JsonElement claims, string client)
    {
        if (!claims.TryGetProperty("aud", out var aud) || claims.Str("azp", client) != client) return false;
        if (aud.ValueKind == JsonValueKind.String) return aud.GetString() == client;
        return aud.ValueKind == JsonValueKind.Array && (aud.GetArrayLength() == 1 || claims.Str("azp") == client) &&
            aud.EnumerateArray().Any(a => a.GetString() == client);
    }

    private static string RandomValue() => Encode(RandomNumberGenerator.GetBytes(32));
    private static string Encode(byte[] data) => Convert.ToBase64String(data).TrimEnd('=').Replace('+', '-').Replace('/', '_');
    private static byte[] Decode(string value) => Convert.FromBase64String(value.Replace('-', '+').Replace('_', '/')
        .PadRight((value.Length + 3) / 4 * 4, '='));
}
