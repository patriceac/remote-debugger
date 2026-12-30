using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

#if RD_NATIVE_DESKTOP
internal static class Manifest
#else
internal sealed record Manifest(string Product, string Version, string Sha256, int Size, string Signature)
#endif
{
    internal const int ChunkSize = 16 * 1024 * 1024;

#if !RD_NATIVE_DESKTOP
    internal static Manifest Parse(byte[] data, X509Certificate2 publisher)
    {
        var release = JsonSerializer.Deserialize<Manifest>(data, new JsonSerializerOptions(JsonSerializerDefaults.Web)) ?? throw new InvalidDataException();
        if (release.Product != "RemoteDebugger.Windows.v1" || release.Size is <= 0 or > 32 * ChunkSize ||
            !System.Version.TryParse(release.Version, out var version) || version.Build < 0 ||
            version.Revision >= 0 || version.ToString(3) != release.Version ||
            release.Sha256 is not { Length: 64 } || !release.Sha256.All(char.IsAsciiHexDigitUpper) ||
            release.Signature is not { Length: > 0 and <= 1024 })
            throw new InvalidDataException("Invalid Windows release.");
        var message = FormattableString.Invariant($"{release.Product}|{release.Version}|{release.Sha256}|{release.Size}");
        using var key = publisher.GetRSAPublicKey() ?? throw new CryptographicException();
        if (!key.VerifyData(Encoding.UTF8.GetBytes(message), Convert.FromBase64String(release.Signature),
                HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1))
            throw new CryptographicException("Untrusted release.");
        return release;
    }

    internal bool IsNewer(string installed, string? failed) =>
        Sha256 != failed && UpdatePolicy.ReleaseVersion(Version) > UpdatePolicy.ReleaseVersion(installed);
#endif
}
