using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed partial class MaintenanceClient
{
#if RD_NATIVE_DESKTOP
    internal async Task<CatalogEntry[]> CatalogAsync(CancellationToken ct) =>
        (await NativeMaintenanceClient.RequestAsync(new { action = "list", root = Path.GetFullPath(root) }, ct)).Entries
            ?? throw new InvalidDataException();

    internal Task RemoveAsync(string id, CancellationToken ct) =>
        NativeMaintenanceClient.RequestAsync(new { action = "remove", root = Path.GetFullPath(root), id }, ct);

    internal async Task<CatalogEntry> AddAsync(CatalogCandidate candidate, CancellationToken ct, IProgress<int>? progress = null) =>
        (await NativeMaintenanceClient.RequestAsync(new { action = "add", root = Path.GetFullPath(root) }, ct, candidate.Review, progress)).Entry
            ?? throw new InvalidDataException();

    internal async Task<object> CatalogCommandAsync(string verb, string query, string file, string wingetId,
        string version, string id, CancellationToken ct) =>
        (await NativeMaintenanceClient.RequestAsync(new { action = "command", root = Path.GetFullPath(root),
            verb, query, file, wingetId, version, id }, ct)).Result ?? throw new InvalidDataException();
#else
    internal async Task<CatalogEntry[]> CatalogAsync(CancellationToken ct)
    {
        var entries = JsonSerializer.Deserialize<CatalogEntry[]>(await SendAsync("/catalog", ct), Json.Options)
            ?? throw new InvalidDataException();
        foreach (var entry in entries) entry.Verify();
        return entries;
    }

    internal Task RemoveAsync(string id, CancellationToken ct) => SendAsync("/catalog/remove", ct, new { id });

    internal async Task<CatalogEntry> AddAsync(CatalogCandidate candidate, CancellationToken ct, IProgress<int>? progress = null)
    {
        var admin = new UpdateAdminStore(root);
        admin.RequireController();
        // Re-open read-only against replacement for the entire transfer. The
        // controller signs only the reviewed file, including its publisher.
        using var file = File.OpenRead(candidate.FileName);
        if (file.Length != candidate.Entry.Size ||
            Convert.ToHexString(await SHA256.HashDataAsync(file, ct)) != candidate.Entry.Sha256)
            throw new InvalidDataException("The selected installer has changed. Review it again.");
        var entry = admin.Sign(candidate.Entry);
        await SendAsync("/catalog/start", ct, entry);
        file.Position = 0;
        var block = new byte[CatalogEntry.ChunkSize];
        for (int i = 0; file.Position < file.Length; i++)
        {
            int length = (int)Math.Min(block.Length, file.Length - file.Position);
            await file.ReadExactlyAsync(block.AsMemory(0, length), ct);
            await SendAsync($"/catalog/{entry.Sha256}/{i}", ct, new { data = length == block.Length ? block : block[..length] });
            progress?.Report((int)(file.Position * 99 / file.Length));
        }
        await SendAsync("/catalog/commit", ct, new { id = entry.Id });
        progress?.Report(100);
        return entry;
    }

    internal async Task<object> CatalogCommandAsync(string verb, string query, string file, string wingetId,
        string version, string id, CancellationToken ct)
    {
        new UpdateAdminStore(root).RequireController();
        if (verb == "catalog-list")
        {
            var entries = await CatalogAsync(ct);
            return new { ok = true, entries = entries.Select(e => e with { Signature = "" }) };
        }
        if (verb == "catalog-remove")
        {
            await RemoveAsync(id, ct);
            return new { ok = true, id };
        }
        if (verb == "catalog-search") return new { ok = true, results = await CatalogSources.SearchAsync(query, ct) };
        if (string.IsNullOrEmpty(file) == string.IsNullOrEmpty(wingetId))
            throw new ArgumentException("Specify either --file or --winget and --version.");
        using var candidate = file.Length != 0 ? await CatalogSources.InspectAsync(file, ct)
            : await CatalogSources.DownloadAsync(new WingetResult(wingetId, wingetId, version), ct);
        if (verb == "catalog-review") return new { ok = true, candidate.Entry };
        var entry = await AddAsync(candidate, ct);
        return new { ok = true, entry = entry with { Signature = "" } };
    }
#endif
}
