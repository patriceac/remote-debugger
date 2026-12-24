using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using Microsoft.Win32.SafeHandles;
using RemoteDebugger.Core;

namespace RemoteDebugger.Updater;

internal sealed record Manifest(string Product, string Version, string Sha256, int Size, string Signature)
{
    internal const int ChunkSize = 16 * 1024 * 1024;

    internal static Manifest Parse(byte[] data, X509Certificate2 publisher)
    {
        var release = JsonSerializer.Deserialize<Manifest>(data, Durable.Json) ?? throw new InvalidDataException();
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
}

// Only for reporting installed state. Installation and recovery always verify the actual bytes.
internal sealed class PollHash(string path)
{
    [StructLayout(LayoutKind.Sequential)]
    private struct BasicInfo { public long Created, Accessed, Written, Changed; public uint Attributes; }
    [StructLayout(LayoutKind.Sequential)]
    private readonly record struct FileId(ulong Volume, Guid Id);
    [DllImport("kernel32.dll")]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle file, int kind, out BasicInfo info, int size);
    [DllImport("kernel32.dll")]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle file, int kind, out FileId id, int size);

    internal sealed record Stamp(ulong Volume, Guid Id, long Length, long Written, long Changed);
    internal Stamp? Previous { get; private set; }
    private string? hash;

    internal string Read(bool force = false, Stamp? saved = null, string? verifiedHash = null)
    {
        // Hold one read-only handle across the metadata check and any required hash.
        using var file = File.OpenRead(path);
        const int fileBasicInfo = 0, fileIdInfo = 18;
        if (!GetFileInformationByHandleEx(file.SafeFileHandle, fileBasicInfo, out BasicInfo info, Marshal.SizeOf<BasicInfo>()) ||
            !GetFileInformationByHandleEx(file.SafeFileHandle, fileIdInfo, out FileId id, Marshal.SizeOf<FileId>()) ||
            info.Changed == 0 || id.Id == Guid.Empty)
        {
            Previous = null;
            return Package.Hash(file);
        }
        var current = new Stamp(id.Volume, id.Id, file.Length, info.Written, info.Changed);
        if (!force && hash != null && Previous == current) return hash;
        hash = !force && saved == current && verifiedHash != null ? verifiedHash : Package.Hash(file);
        Previous = current;
        return hash;
    }
}

internal static class Package
{
    internal static string Hash(Stream file) => Convert.ToHexString(SHA256.HashData(file));

    internal static string Hash(string path)
    {
        using var file = File.OpenRead(path);
        return Hash(file);
    }

    internal static void Verify(string path, string version, string sha256, string publisher)
    {
        using var held = File.OpenRead(path);
        if (!UpdatePolicy.FixedHexEquals(Hash(held), sha256))
            throw new InvalidDataException("Unexpected release bytes.");
        AuthenticodeVerifier.VerifyPinnedTrusted(path, publisher);
        var info = FileVersionInfo.GetVersionInfo(path);
        if (info.OriginalFilename != "RemoteDebugger.dll" || info.ProductName != "RemoteDebugger" ||
            UpdatePolicy.ReleaseVersion(info.FileVersion) != UpdatePolicy.ReleaseVersion(version))
            throw new InvalidDataException("Wrong product or version.");
    }
}
