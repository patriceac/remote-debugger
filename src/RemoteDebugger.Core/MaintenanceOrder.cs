using System.Security.Cryptography;
using System.Text;
using System.Text.Json.Serialization;

namespace RemoteDebugger.Core;

// Signed separately from transport authentication. Neither the relay nor a
// recipient can repurpose an order for a different product, device or account.
public sealed record MaintenanceOrder(string Id, string Actor, string Target, string Operation, string PackageId,
    string Version, string Sha256, string Account, long Issued, long Expires, string Signature)
{
    public const string Debugger = "remote-debugger", Solitaire = "solitaire-collection";
    public const long MaxAge = 7 * 86400;
    [JsonIgnore] public bool IsSoftware => Operation == "install";
    public static bool Hash(string? value) => value is { Length: 64 } && value.All(char.IsAsciiHexDigitUpper);
    public static bool Release(string? value) => value is { Length: <= 32 } && System.Version.TryParse(value, out var v) &&
        v.Major <= 99999 && v.Minor <= 99999 && v.Build is >= 0 and <= 99999 && v.Revision == -1 && v.ToString(3) == value;

    public static bool Label(string? s, int maximum) => s is { Length: > 0 } && s.Length <= maximum &&
        char.IsAsciiLetterOrDigit(s[0]) && s.All(c => char.IsAsciiLetterOrDigit(c) || c is '.' or '_' or '+' or '-');
    public static bool Catalog(string? id, string? version, string? hash) =>
        Hash(hash) && id == "app-" + hash!.ToLowerInvariant() && Label(version, 48);

    public static string UserId(string target, string sid)
    {
        if (!Hash(target) || string.IsNullOrWhiteSpace(sid)) throw new ArgumentException("Missing device or account.");
        return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes($"RemoteDebugger.WindowsUser.v1|{target}|{sid}")));
    }

    private byte[] Message()
    {
        if (Id is not { Length: 32 } || !Id.All(char.IsAsciiHexDigitLower) || !Hash(Actor) || !Hash(Target) ||
            !Hash(Sha256) || Issued <= 0 || Expires <= Issued || Expires - Issued > MaxAge ||
            !(IsSoftware ? Hash(Account) && (PackageId == Solitaire && Release(Version) || Catalog(PackageId, Version, Sha256))
                         : Operation is "repair" or "rollback" && PackageId == Debugger && Account == "-" && Release(Version)))
            throw new InvalidDataException("Invalid maintenance order.");
        return Encoding.UTF8.GetBytes(FormattableString.Invariant(
            $"RemoteDebugger.Maintenance.v1|{Id}|{Actor}|{Target}|{Operation}|{PackageId}|{Version}|{Sha256}|{Account}|{Issued}|{Expires}"));
    }

    public MaintenanceOrder Sign(ECDsa key) => this with
    {
        Signature = Convert.ToBase64String(key.SignData(Message(), HashAlgorithmName.SHA256))
    };

    public void Verify(string target, DateTimeOffset now, string publicKey = MaintenanceAuthority.PublicKey)
    {
        long time = now.ToUnixTimeSeconds();
        if (target != Target || Issued > time + 120 || Expires <= time || Signature is not { Length: 88 })
            throw new UnauthorizedAccessException("Incorrect target, expired or unsigned maintenance request.");
        using var key = ECDsa.Create();
        key.ImportSubjectPublicKeyInfo(Convert.FromBase64String(publicKey), out _);
        if (!key.VerifyData(Message(), Convert.FromBase64String(Signature), HashAlgorithmName.SHA256))
            throw new UnauthorizedAccessException("Invalid administrator signature.");
    }
}

public static class MaintenanceAuthority
{
    // Fixture builds use a public, disposable test authority, never real credentials.
#if REMOTEDEBUGGER_UPDATE_ACCEPTANCE
    public const string PublicKey = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE19IJpleMRXsNXWgvgqOigzVOON1teOo3sLF+M7fPnL2kbAWXbnLTaYlL4vipc57+ElM30kB2bg84XoYDWWc2Zw==";
#else
    // Public authority only. The matching private key never ships with the app.
    public const string PublicKey = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";
#endif
}
