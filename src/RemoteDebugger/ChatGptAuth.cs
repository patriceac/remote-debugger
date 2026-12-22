using System.Net.Http;
using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record ChatGptProfile(string ClientId, string Subject, string Email, string IdToken = "",
    string AccessToken = "", string RefreshToken = "", long Expires = 0, string Scope = "", bool Reconsent = false)
{
    internal bool Allowed
    {
        get
        {
            var scopes = Scope.Split(' ');
            return scopes.Contains("resource.invoke") && scopes.Contains("chatgpt.tokens.use.direct");
        }
    }
    internal ChatGptProfile SignedOut(bool reconsent = false) => new(ClientId, Subject, Email, Reconsent: reconsent);
    public override string ToString() => nameof(ChatGptProfile);
}

/// <summary>Local ChatGPT registrations are independent of remote device enrollment and support sessions.</summary>
internal sealed class ChatGptAuth
{
    private sealed record Store(string Host, int Selected, ChatGptProfile[] Profiles);
    private static readonly HttpClient Http = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(20), MaxResponseContentBufferSize = 128 * 1024 };
    private readonly string path;
    private readonly ChatGptAuthFlow flow;
    private readonly object gate = new();
    private readonly SemaphoreSlim refresh = new(1, 1);
    private CancellationTokenSource? login;
    private Store store = new("", -1, []);

    internal ChatGptAuth(string? root = null) : this(root ?? Vault.DefaultRoot, Http) { }

    internal ChatGptAuth(string root, HttpClient http)
    {
        path = Path.Combine(root, "ChatGPT", "accounts.dpapi");
        flow = new(http);
        if (!File.Exists(path)) return;
        try
        {
            byte[] data = Vault.Read(path);
            try
            {
                var saved = JsonSerializer.Deserialize<Store>(data, Json.Options);
                if (saved is { Host.Length: > 0, Profiles: not null } && saved.Selected >= -1 && saved.Selected < saved.Profiles.Length)
                    store = saved;
            }
            finally { CryptographicOperations.ZeroMemory(data); }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException or JsonException) { }
    }

    private ChatGptProfile? Active => store.Selected < 0 ? null : store.Profiles[store.Selected];
    private string Label(int index) => store.Profiles[index].Email + (store.Profiles.Length > 1 ? $" · {index + 1}" : "");
    internal int Selected { get { lock (gate) return store.Selected; } }
    internal bool SignedIn { get { lock (gate) return Active is { Allowed: true, AccessToken.Length: > 0 }; } }
    internal string Account { get { lock (gate) return Active is { IdToken.Length: > 0 } ? Label(store.Selected) : ""; } }
    internal IReadOnlyList<string> Accounts { get { lock (gate) return Enumerable.Range(0, store.Profiles.Length).Select(Label).ToArray(); } }

    internal async Task SignInAsync(int index, Action<Uri> launchBrowser, string returnText, CancellationToken token)
    {
        using var attempt = CancellationTokenSource.CreateLinkedTokenSource(token);
        try
        {
            ChatGptProfile? previous;
            string host;
            lock (gate)
            {
                token.ThrowIfCancellationRequested();
                if (index < -1 || index >= store.Profiles.Length) throw new ChatGptException(ChatGptError.SignIn);
                login?.Cancel();
                login = attempt;
                if (store.Host.Length == 0) Save(store with { Host = $"urn:uuid:{Guid.NewGuid():D}" });
                host = store.Host;
                previous = index < 0 ? null : store.Profiles[index];
            }
            var profile = await flow.SignInAsync(host, previous, launchBrowser, returnText, attempt.Token);
            lock (gate)
            {
                attempt.Token.ThrowIfCancellationRequested();
                Save(profile);
                if (!profile.Allowed) throw new ChatGptException(ChatGptError.Restricted);
            }
        }
        catch (OperationCanceledException) when (attempt.IsCancellationRequested) { throw; }
        catch (Exception ex) when (ex is not ChatGptException) { throw new ChatGptException(ChatGptError.Unavailable); }
        finally { lock (gate) if (login == attempt) login = null; }
    }

    internal async Task<string> AccessTokenAsync(bool forceRefresh, CancellationToken token)
    {
        await refresh.WaitAsync(token).ConfigureAwait(false);
        try
        {
            ChatGptProfile before;
            lock (gate)
            {
                before = Active ?? throw new ChatGptException(ChatGptError.SignIn);
                if (before.IdToken.Length == 0) throw new ChatGptException(ChatGptError.SignIn);
                if (!before.Allowed) throw new ChatGptException(ChatGptError.Restricted);
                if (!forceRefresh && before.Expires > DateTimeOffset.UtcNow.ToUnixTimeSeconds() + 60) return before.AccessToken;
            }

            ChatGptProfile next;
            try { next = await flow.RefreshAsync(before, token).ConfigureAwait(false); }
            catch (ChatGptException ex) when (ex.Reason is ChatGptError.SignIn or ChatGptError.Restricted)
            {
                lock (gate) if (ReferenceEquals(Active, before)) Save(before.SignedOut(ex.Reason == ChatGptError.Restricted));
                throw;
            }
            lock (gate)
            {
                if (ReferenceEquals(Active, before))
                {
                    Save(next);
                    if (!next.Allowed) throw new ChatGptException(ChatGptError.Restricted);
                    token.ThrowIfCancellationRequested();
                    return next.AccessToken;
                }
            }
            // A sign-out or account switch won the race. Never reinstall the old grant.
            await flow.RevokeAsync(next).ConfigureAwait(false);
            throw new ChatGptException(ChatGptError.SignIn);
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested) { throw; }
        catch (Exception ex) when (ex is not ChatGptException) { throw new ChatGptException(ChatGptError.Unavailable); }
        finally { refresh.Release(); }
    }

    internal async Task SignOutAsync()
    {
        ChatGptProfile profile;
        lock (gate)
        {
            login?.Cancel();
            if (Active is not { } current) return;
            profile = current;
            Save(profile.SignedOut());
        }
        await flow.RevokeAsync(profile).ConfigureAwait(false);
    }

    private void Save(ChatGptProfile profile)
    {
        var profiles = store.Profiles.ToList();
        int index = profiles.FindIndex(p => p.ClientId == profile.ClientId);
        if (index < 0) { index = profiles.Count; profiles.Add(profile); }
        else if (profiles[index].Subject != profile.Subject) throw new ChatGptException(ChatGptError.SignIn);
        else profiles[index] = profile;
        Save(new Store(store.Host, index, profiles.ToArray()));
    }

    private void Save(Store next)
    {
        byte[] data = JsonSerializer.SerializeToUtf8Bytes(next, Json.Options);
        try { Vault.Save(path, data); store = next; }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException)
        { throw new ChatGptException(ChatGptError.Unavailable); }
        finally { CryptographicOperations.ZeroMemory(data); }
    }
}
