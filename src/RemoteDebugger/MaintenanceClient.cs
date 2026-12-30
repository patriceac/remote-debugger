using System.Net;
using System.Net.Http;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record MaintenanceDevice(string Fingerprint, string Target, string Account, string AccountName,
    bool Active, DateTimeOffset? SeenUtc, string? Version, string? Sha256, string? UpdaterVersion);
internal sealed record MaintenanceJob(MaintenanceOrder Order, string State, string Detail, DateTimeOffset UpdatedUtc);
internal sealed record MaintenanceStatus(MaintenanceDevice[] Devices, MaintenanceJob[] Jobs)
{
#if !RD_NATIVE_DESKTOP
    internal MaintenanceDevice Find(string fingerprint) =>
        Devices.SingleOrDefault(x => x.Fingerprint == fingerprint && MaintenanceOrder.Hash(fingerprint)) ??
        throw new InvalidOperationException("This PC has no enrolled independent updater.");
#endif
}

#if RD_NATIVE_DESKTOP
internal sealed record MaintenanceRelease(string Product, string Version, string Sha256);
#endif

internal sealed partial class MaintenanceClient(string root)
{
#if RD_NATIVE_DESKTOP
    private async Task<T> JobAsync<T>(object job, CancellationToken ct)
    {
        var response = await NativeMaintenanceClient.RequestAsync(new { action = "jobs", root = Path.GetFullPath(root), job }, ct);
        var result = response.Result ?? throw new InvalidDataException();
        return result.Deserialize<T>(Json.Options) ?? throw new InvalidDataException();
    }

    internal Task<MaintenanceStatus> StatusAsync(CancellationToken ct) =>
        JobAsync<MaintenanceStatus>(new { kind = "status" }, ct);

    internal Task<MaintenanceRelease> SoftwareAsync(CancellationToken ct) =>
        JobAsync<MaintenanceRelease>(new { kind = "software" }, ct);

    internal Task<MaintenanceRelease> DebuggerAsync(CancellationToken ct) =>
        JobAsync<MaintenanceRelease>(new { kind = "debugger" }, ct);

    internal Task<string> SubmitAsync(MaintenanceDevice device, string operation, string version, string sha256,
        string account, CancellationToken ct, string packageId) =>
        JobAsync<string>(new { kind = "submit", device.Target, operation, packageId, version, sha256,
            account, deviceAccount = device.Account }, ct);

    internal Task<JsonElement> CommandAsync(string verb, string device, string account, string package, string id, CancellationToken ct) =>
        JobAsync<JsonElement>(new { kind = "command", verb, device, account, package, id }, ct);
#else
    private static readonly HttpClient Http = new(new HttpClientHandler
    {
        AllowAutoRedirect = false, UseCookies = false, UseDefaultCredentials = false
    }) { Timeout = TimeSpan.FromSeconds(30), MaxResponseContentBufferSize = 1024 * 1024 };

    private async Task<byte[]> SendAsync(string suffix, CancellationToken ct, object? body = null)
    {
        var settings = InternetSettings.Load(root);
        if (settings is not { IsProtected: true } || settings.RelayUrl.TrimEnd('/') != WindowsFeed.Origin)
            throw new InvalidOperationException("Private Windows maintenance is unavailable.");
        new UpdateAdminStore(root).RequireController();
        var bytes = body == null ? [] : JsonSerializer.SerializeToUtf8Bytes(body, Json.Options);
        using var request = new HttpRequestMessage(body == null ? HttpMethod.Get : HttpMethod.Post,
            WindowsFeed.Origin + "/v1/windows/jobs" + suffix);
        if (body != null) request.Content = new ByteArrayContent(bytes) { Headers = { ContentType = new("application/json") } };
        DeviceProof.Authorize(request, bytes, root, settings);
        using var response = await Http.SendAsync(request, ct);
        if (response.StatusCode == HttpStatusCode.Conflict)
            throw new InvalidOperationException("The job is already running, completed or superseded. Refresh the PC status.");
        if (response.StatusCode != (body == null ? HttpStatusCode.OK : HttpStatusCode.NoContent))
            throw new HttpRequestException("Maintenance request refused.", null, response.StatusCode);
        return await response.Content.ReadAsByteArrayAsync(ct);
    }

    internal async Task<MaintenanceStatus> StatusAsync(CancellationToken ct) =>
        JsonSerializer.Deserialize<MaintenanceStatus>(await SendAsync("/status", ct), Json.Options) ?? throw new InvalidDataException();

    internal async Task<UserPackage> SoftwareAsync(CancellationToken ct) =>
        UserPackage.Parse(await SendAsync("/software.json", ct));

    internal async Task<Manifest> DebuggerAsync(CancellationToken ct)
    {
        using var publisher = new X509Certificate2(X509Certificate.CreateFromSignedFile(Environment.ProcessPath!));
        return Manifest.Parse(await SendAsync("/latest.json", ct), publisher);
    }

    internal Task CancelAsync(string id, CancellationToken ct) =>
        Guid.TryParseExact(id, "N", out _) ? SendAsync("/cancel", ct, new { id }) : throw new ArgumentException("Invalid job ID.");

    internal async Task<string> SubmitAsync(MaintenanceDevice device, string operation, string version, string sha256,
        string account, CancellationToken ct, string packageId = MaintenanceOrder.Solitaire)
    {
        if (operation == "install" && (device.Account != account || !MaintenanceOrder.Hash(account)))
            throw new InvalidOperationException("Select the Windows account for this installation.");
        var actor = AgentServer.StoredFingerprint(root) ?? throw new InvalidOperationException("Missing controller identity.");
        long now = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        var order = new MaintenanceOrder(Guid.NewGuid().ToString("N"), actor, device.Target, operation,
            operation == "install" ? packageId : MaintenanceOrder.Debugger,
            version, sha256, account, now, now + MaintenanceOrder.MaxAge, "");
        var signed = new UpdateAdminStore(root).Sign(order);
        await SendAsync("", ct, signed);
        return order.Id;
    }

    internal async Task<object> CommandAsync(string verb, string device, string account, string package, string id, CancellationToken ct)
    {
        if (verb == "maintenance-cancel")
        {
            await CancelAsync(id, ct);
            return new { ok = true, id, state = "cancelled" };
        }
        var status = await StatusAsync(ct);
        if (verb == "maintenance-status")
            return new
            {
                ok = true, status.Devices,
                jobs = status.Jobs.Select(j => new { j.Order.Id, j.Order.Target, j.Order.Operation, j.Order.PackageId,
                    j.Order.Account, j.Order.Version, j.Order.Expires, j.State, j.Detail, j.UpdatedUtc })
            };
        var target = status.Find(device.ToUpperInvariant());
        string job;
        switch (verb)
        {
            case "maintenance-install" when package == MaintenanceOrder.Solitaire:
                var software = await SoftwareAsync(ct);
                job = await SubmitAsync(target, "install", software.Version, software.Sha256, account.ToUpperInvariant(), ct);
                break;
            case "maintenance-install":
                var entry = (await CatalogAsync(ct)).SingleOrDefault(e => e.Id == package)
                    ?? throw new InvalidOperationException("The selected application is absent from the private catalog.");
                job = await SubmitAsync(target, "install", entry.Version, entry.Sha256, account.ToUpperInvariant(), ct, entry.Id);
                break;
            case "maintenance-repair":
                var latest = await DebuggerAsync(ct);
                job = await SubmitAsync(target, "repair", latest.Version, latest.Sha256, "-", ct);
                break;
            case "maintenance-rollback" when target.Version != null && target.Sha256 != null:
                job = await SubmitAsync(target, "rollback", target.Version, target.Sha256, "-", ct);
                break;
            default: throw new ArgumentException("Unknown package, missing installed version, or invalid maintenance operation.");
        }
        return new { ok = true, id = job, state = "queued" };
    }
#endif
}
