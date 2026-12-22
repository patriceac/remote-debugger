using System.Collections.Specialized;
using System.Net;
using System.Net.Http;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Web;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class ChatGptAuthTests : IDisposable
{
    private readonly DirectoryInfo root = Directory.CreateTempSubdirectory("RemoteDebuggerAuth-");
    private readonly Provider provider = new();
    private readonly HttpClient http;

    public ChatGptAuthTests() => http = new HttpClient(provider);
    public void Dispose() { http.Dispose(); root.Delete(true); }

    [Fact]
    public async Task BrowserBindingAndRotatingGrantSurviveReopeningAndSignOutKeepsTheRegistration()
    {
        var auth = new ChatGptAuth(root.FullName, http);
        await Login(auth);
        string host = provider.Query["ext_agent_host_id"]!;
        Assert.StartsWith("urn:uuid:", host);
        Assert.Equal("dynamic_agent_client", provider.Query["client_id"]);
        Assert.Equal("Remote Debugger", provider.Query["agent_name_hint"]);
        Assert.True(auth.SignedIn);
        Assert.Equal("first-access", await auth.AccessTokenAsync(false, default));
        Assert.DoesNotContain("first-access", Encoding.UTF8.GetString(File.ReadAllBytes(root.GetFiles("*.dpapi", SearchOption.AllDirectories).Single().FullName)));

        auth = new ChatGptAuth(root.FullName, http);
        Assert.Equal("rotated-access", await auth.AccessTokenAsync(true, default));
        auth = new ChatGptAuth(root.FullName, http);
        await auth.SignOutAsync();
        Assert.Equal("rotated-refresh", provider.Revoked);
        Assert.Empty(auth.Account);
        Assert.False(auth.SignedIn);
        Assert.Single(auth.Accounts);
        await Login(auth, 0);
        Assert.Equal(host, provider.Query["ext_agent_host_id"]);
        Assert.Equal("registration-1", provider.Query["client_id"]);
        Assert.Null(provider.Query["agent_name_hint"]);
        Assert.Null(provider.Query["id_token_hint"]);
        provider.Client = "registration-2";
        await Login(auth);
        Assert.Equal(1, auth.Selected);
        Assert.Equal(2, auth.Accounts.Distinct().Count());
    }

    [Fact]
    public async Task InvalidIdentityOrMissingGrantCannotAuthorizeRequests()
    {
        var auth = new ChatGptAuth(root.FullName, http);
        provider.WrongSignature = true;
        Assert.Equal(ChatGptError.SignIn, (await Assert.ThrowsAsync<ChatGptException>(() => Login(auth))).Reason);
        provider.WrongSignature = false;
        provider.WrongNonce = true;
        Assert.Equal(ChatGptError.SignIn, (await Assert.ThrowsAsync<ChatGptException>(() => Login(auth))).Reason);
        Assert.Empty(auth.Accounts);
        provider.WrongNonce = false;
        provider.Scope = "openid email";
        Assert.Equal(ChatGptError.Restricted, (await Assert.ThrowsAsync<ChatGptException>(() => Login(auth))).Reason);
        Assert.False(auth.SignedIn);
        Assert.Equal(ChatGptError.Restricted, (await Assert.ThrowsAsync<ChatGptException>(() => auth.AccessTokenAsync(false, default))).Reason);
        provider.Scope = "resource.invoke chatgpt.tokens.use.direct";
        await Login(auth, 0);
        Assert.Equal("consent", provider.Query["prompt"]);
        Assert.True(auth.SignedIn);
    }

    private async Task Login(ChatGptAuth auth, int index = -1)
    {
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        var pending = auth.SignInAsync(index, url => provider.Query = HttpUtility.ParseQueryString(url.Query), "Return", timeout.Token);
        var callback = new Uri(provider.Query["redirect_uri"]!);
        Assert.Equal("127.0.0.1", callback.Host);
        Assert.Equal("/auth/callback", callback.AbsolutePath);
        using var browser = new HttpClient(new HttpClientHandler { AllowAutoRedirect = false, UseProxy = false });
        await browser.GetStringAsync(callback + "?state=wrong&error=access_denied", timeout.Token);
        Assert.False(pending.IsCompleted);
        string client = index < 0 ? "&client_id=" + provider.Client : "";
        await browser.GetStringAsync(callback + "?code=test&state=" + provider.Query["state"] + client, timeout.Token);
        await pending;
    }

    // Only the callback uses a loopback socket. No real credentials or external network access.
    private sealed class Provider : HttpMessageHandler
    {
        private readonly RSA signer = RSA.Create(2048);
        internal NameValueCollection Query = new();
        internal string Client = "registration-1", Scope = "resource.invoke chatgpt.tokens.use.direct";
        internal string? Revoked;
        internal bool WrongNonce, WrongSignature;
        protected override void Dispose(bool disposing) { if (disposing) signer.Dispose(); base.Dispose(disposing); }
        private static string Encode(byte[] data) => Convert.ToBase64String(data).TrimEnd('=').Replace('+', '-').Replace('/', '_');
        private static HttpResponseMessage Reply(object value) => new(HttpStatusCode.OK) { Content = new StringContent(JsonSerializer.Serialize(value)) };

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken token)
        {
            const string issuer = "https://auth.openai.com";
            Assert.Equal(issuer, request.RequestUri!.GetLeftPart(UriPartial.Authority));
            if (request.RequestUri.AbsolutePath == "/.well-known/jwks.json")
            {
                var key = signer.ExportParameters(false);
                return Reply(new { keys = new[] { new { kty = "RSA", kid = "1", n = Encode(key.Modulus!), e = Encode(key.Exponent!) } } });
            }
            var form = HttpUtility.ParseQueryString(await request.Content!.ReadAsStringAsync(token));
            Assert.Equal(Client, form["client_id"]);
            if (request.RequestUri.AbsolutePath == "/api/accounts/oauth/revoke")
            {
                Revoked = form["token"];
                return new(HttpStatusCode.OK);
            }
            Assert.Equal("/api/accounts/oauth/token", request.RequestUri.AbsolutePath);
            Assert.Equal("https://api.openai.com/v1", form["resource"]);
            if (form["grant_type"] == "refresh_token")
            {
                Assert.Equal("first-refresh", form["refresh_token"]);
                return Reply(new { token_type = "Bearer", access_token = "rotated-access", refresh_token = "rotated-refresh", expires_in = 3600 });
            }
            Assert.Equal(Query["redirect_uri"], form["redirect_uri"]);
            Assert.Equal(Query["code_challenge"], Encode(SHA256.HashData(Encoding.ASCII.GetBytes(form["code_verifier"]!))));
            string data = Encode(JsonSerializer.SerializeToUtf8Bytes(new { alg = "RS256", kid = "1" })) + "." +
                Encode(JsonSerializer.SerializeToUtf8Bytes(new { iss = issuer, aud = Client, sub = "account", email = "test@example.org",
                    nonce = WrongNonce ? "wrong" : Query["nonce"], exp = DateTimeOffset.UtcNow.ToUnixTimeSeconds() + 300 }));
            byte[] signature = signer.SignData(Encoding.ASCII.GetBytes(data), HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
            if (WrongSignature) signature[0] ^= 1;
            string id = data + "." + Encode(signature);
            return Reply(new { token_type = "Bearer", scope = Scope, id_token = id, access_token = "first-access", refresh_token = "first-refresh", expires_in = 3600 });
        }
    }
}
