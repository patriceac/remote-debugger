using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// There are no arguments, paths, URLs or scripts in a catalog record.
// Changing any byte gives the installer a different ID and needs a new review.
internal sealed record CatalogEntry(string Id, string Name, string Version, string Kind, string Source, string WingetId,
    string Publisher, string PublisherSha256, string Sha256, int Size, string Signature)
{
    internal const int ChunkSize = 1024 * 1024;
    internal const int MaximumSize = 512 * ChunkSize;
#if !RD_NATIVE_DESKTOP
    internal string Extension => Kind switch { "msi" => ".msi", "msix" => ".msix", _ => ".exe" };
#endif
    private static bool Label(string? s) => s is { Length: > 0 and <= 160 } && s == s.Trim() && s.All(c =>
        !char.IsControl(c) && char.GetUnicodeCategory(c) != System.Globalization.UnicodeCategory.Format && c is not ('|' or '\u2028' or '\u2029' or >= '\u202A' and <= '\u202E' or >= '\u2066' and <= '\u2069'));

    internal byte[] Message()
    {
        if (!MaintenanceOrder.Catalog(Id, Version, Sha256) || !Label(Name) || !Label(Publisher) ||
            !MaintenanceOrder.Hash(PublisherSha256) || Size is <= 0 or > MaximumSize ||
            Kind is not ("inno" or "msi" or "msix" or "nsis") ||
            !(Source == "file" && WingetId == "" || Source == "winget" && MaintenanceOrder.Label(WingetId, 128)))
            throw new InvalidDataException("This application does not have a supported, verifiable installer.");
        return Encoding.UTF8.GetBytes(FormattableString.Invariant(
            $"RemoteDebugger.Catalog.v1|{Id}|{Name}|{Version}|{Kind}|{Source}|{WingetId}|{Publisher}|{PublisherSha256}|{Sha256}|{Size}"));
    }

    internal CatalogEntry Sign(ECDsa key) => this with
    { Signature = Convert.ToBase64String(key.SignData(Message(), HashAlgorithmName.SHA256)) };

    internal void Verify(MaintenanceOrder? order = null, string authority = MaintenanceAuthority.PublicKey)
    {
        if (order != null && (!order.IsSoftware || order.PackageId != Id || order.Sha256 != Sha256 || order.Version != Version))
            throw new InvalidDataException("Catalog entry does not match the authorized package.");
        using var key = ECDsa.Create();
        key.ImportSubjectPublicKeyInfo(Convert.FromBase64String(authority), out _);
        if (Signature is not { Length: 88 } ||
            !key.VerifyData(Message(), Convert.FromBase64String(Signature), HashAlgorithmName.SHA256))
            throw new UnauthorizedAccessException("Unverified catalog entry.");
    }

#if !RD_NATIVE_DESKTOP
    internal static CatalogEntry Parse(byte[] metadata, MaintenanceOrder order)
    {
        if (metadata.Length is 0 or > 8192) throw new InvalidDataException();
        var entry = JsonSerializer.Deserialize<CatalogEntry>(metadata, Json.Options) ?? throw new InvalidDataException();
        entry.Verify(order);
        return entry;
    }
#endif
}

internal sealed record WingetResult(string Name, string Id, string Version);

#if !RD_NATIVE_DESKTOP
internal sealed class CatalogCandidate(CatalogEntry entry, string file, DirectoryInfo? download = null) : IDisposable
{
    internal CatalogEntry Entry => entry;
    internal string FileName => file;
    public void Dispose()
    {
        if (download == null) return; // Local files always remain with the person who selected them.
        CatalogSources.DiscardDownload(download);
    }
}
#endif
