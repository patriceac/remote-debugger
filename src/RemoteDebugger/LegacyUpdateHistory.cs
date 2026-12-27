using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Older brokers could leave a successful start waiting forever for the controller.
// Only a later broker-confirmed copy of the installed app can supersede that record.
internal static class LegacyUpdateHistory
{
    private sealed record Entry(string TransactionId, UpdateTransactionState State, ExecutableSnapshot Candidate,
        DateTimeOffset ReconnectExpiresUtc, DateTimeOffset UpdatedUtc);
    private static readonly JsonSerializerOptions Options = new(JsonSerializerDefaults.Web);

    private static Entry Read(string path)
    {
        PrivilegedPathSafety.RequireUnderNonReparseRoot(path, Path.GetDirectoryName(path)!);
        var entry = JsonSerializer.Deserialize<Entry>(File.ReadAllBytes(path), Options);
        if (entry?.Candidate is not { Sha256: { Length: 64 }, SignerThumbprint: { Length: 64 } } ||
            !Guid.TryParseExact(entry.TransactionId, "N", out _) ||
            !string.Equals(entry.TransactionId, Path.GetFileNameWithoutExtension(path), StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("Invalid update record.");
        return entry;
    }

    // Polls are read-only. Only callers holding support-update.lock may retire history.
    internal static bool Superseded(string path, string application, bool retire)
    {
        try
        {
            var old = Read(path);
            if (old.State != UpdateTransactionState.RunningPendingRemoteHealth || old.UpdatedUtc == default ||
                old.ReconnectExpiresUtc == default || old.ReconnectExpiresUtc > DateTimeOffset.UtcNow) return false;

            using var image = File.OpenRead(application);
            string hash = Convert.ToHexString(SHA256.HashData(image));
            old.Candidate.Validate();
            if (UpdatePolicy.FixedHexEquals(hash, old.Candidate.Sha256)) return false;
            foreach (var file in Directory.EnumerateFiles(Path.GetDirectoryName(path)!, "*.json"))
            {
                var later = Read(file);
                if (later.State != UpdateTransactionState.Completed || later.UpdatedUtc <= old.UpdatedUtc ||
                    later.Candidate.Size != image.Length || !UpdatePolicy.FixedHexEquals(hash, later.Candidate.Sha256)) continue;
                UpdatePolicy.RequirePinnedPublisher(later.Candidate, old.Candidate.SignerThumbprint);
                UpdatePolicy.RequireNewerRelease(later.Candidate, old.Candidate);
                if (retire) File.Move(path, path + ".superseded");
                return true;
            }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException or
                                   InvalidOperationException or ArgumentException or InvalidDataException)
        {
            System.Diagnostics.Trace.WriteLine(ex.Message);
        }
        return false;
    }
}
