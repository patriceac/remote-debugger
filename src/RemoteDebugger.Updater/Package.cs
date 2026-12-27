using System.Diagnostics;
using System.Security.Cryptography;
using RemoteDebugger.Core;

namespace RemoteDebugger.Updater;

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
