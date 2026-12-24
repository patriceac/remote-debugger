using System.Net;
using System.Net.Http;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class UpdaterEnrollment
{
    private static readonly HttpClient Http = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(30), MaxResponseContentBufferSize = 128 * 1024 };

    internal static bool Ready => File.Exists(WindowsFeed.Receipt) &&
        (string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase) ||
         string.Equals(Environment.ProcessPath, SupportPlatformPaths.ServiceExecutable, StringComparison.OrdinalIgnoreCase));

    internal static string? EligibleIdentity(string root, bool enabled) =>
        enabled && InternetSettings.Load(root) is { IsProtected: true } profile &&
        profile.RelayUrl.TrimEnd('/') == WindowsFeed.Origin && !PrivateAccess.IsRemoved(root, profile)
            ? AgentServer.StoredFingerprint(root) : null;

    internal static Task StartAsync(string root, CancellationToken ct)
    {
        if (!string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase) ||
            !string.Equals(root, Vault.DefaultRoot, StringComparison.OrdinalIgnoreCase)) return Task.CompletedTask;
        return RunAsync(root, ct, () => EligibleIdentity(root, true));
    }

    internal static Task StartMachineAsync(SupportConfiguration config, Func<string?> identity, CancellationToken ct) =>
        RunAsync(UnattendedSupport.Root, ct, identity, config);

    private static async Task RunAsync(string root, CancellationToken ct, Func<string?> identity, SupportConfiguration? service = null)
    {
        int retries = 0;
        while (!ct.IsCancellationRequested && !Ready)
        {
            try
            {
                if (!UpdateTrial.IsPending && !File.Exists(WindowsFeed.Pending) && identity() is { } device)
                {
                    if (service != null) SupportInstaller.PrepareUpdater(service, null);
                    else
                    {
                        var result = await SupportPlatform.BrokerCallAsync("updater.prepare", new { }, ct, 55);
                        if (result.TryGetProperty("machineManaged", out var managed) && managed.GetBoolean()) return;
                    }
                    for (int i = 0; i < 80 && !File.Exists(WindowsFeed.Identity); i++) await Task.Delay(250, ct);
                    var updater = File.ReadAllText(WindowsFeed.Identity);
                    UpdatePolicy.ValidateSha256(updater, "updater identity");
                    byte[] body = JsonSerializer.SerializeToUtf8Bytes(new { updater });
                    using var request = new HttpRequestMessage(HttpMethod.Post, WindowsFeed.Origin + "/v1/windows/enroll")
                        { Content = new ByteArrayContent(body) { Headers = { ContentType = new("application/json") } } };
                    if (identity() != device) continue;
                    DeviceProof.Authorize(request, body, root);
                    using var response = await Http.SendAsync(request, ct);
                    if (response.StatusCode != HttpStatusCode.NoContent)
                        throw new HttpRequestException("Windows updater registration was not accepted.", null, response.StatusCode);
                    ct.ThrowIfCancellationRequested();
                    if (identity() != device) continue;
                    if (service != null) SupportInstaller.PrepareUpdater(service, updater);
                    else await SupportPlatform.BrokerCallAsync("updater.enrolled", new { updater }, ct);
                    return;
                }
            }
            catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Updater enrollment deferred: " + ex.GetType().Name); }
            await Task.Delay(TimeSpan.FromSeconds(++retries < 6 ? 15 : 180), ct).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        }
    }

    internal static async Task<JsonElement> StatusAsync(string root, CancellationToken ct)
    {
        var settings = InternetSettings.Load(root);
        if (settings?.RelayUrl.TrimEnd('/') != WindowsFeed.Origin) throw new InvalidOperationException("No Windows update feed configured.");
        using var request = new HttpRequestMessage(HttpMethod.Get, WindowsFeed.Origin + "/v1/windows/status");
        DeviceProof.Authorize(request, [], root, settings);
        using var response = await Http.SendAsync(request, ct);
        response.EnsureSuccessStatusCode();
        return JsonSerializer.Deserialize<JsonElement>(await response.Content.ReadAsByteArrayAsync(ct));
    }
}

// One handle for each live support session. Windows releases it if the app dies.
internal sealed class UpdateActivity : IDisposable
{
    private EventWaitHandle? handle;
    internal void Set(bool active)
    {
        if (!active) { Dispose(); return; }
        try { handle ??= new EventWaitHandle(true, EventResetMode.ManualReset, WindowsFeed.SessionEvent); }
        catch (Exception ex) when (ex is UnauthorizedAccessException or IOException) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); }
    }
    public void Dispose() => Interlocked.Exchange(ref handle, null)?.Dispose();
}
