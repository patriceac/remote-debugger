using System.Runtime.InteropServices;
using System.Security.Cryptography;
using Microsoft.Win32.SafeHandles;

namespace RemoteDebugger;

// Only the installer and SYSTEM write here. The registered user has read access.
internal sealed record InstalledImages(string Version, string Sha256, string Publisher, string? Application = null, string? Service = null)
{
    internal static string RecordPath => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),
        "RemoteDebugger", "Support", "verified-images.txt");
    private static string CheckedPath(string path) =>
        PrivilegedPathSafety.RequireUnderNonReparseRoot(path, Path.GetPathRoot(path)!);

    // Fixed fields avoid initializing a serializer on the first connection.
    internal void Save(string path)
    {
        if (Application == null || Service == null) return;
        try
        {
            string temp = CheckedPath(path + ".new");
            File.WriteAllLines(temp, [Version, Sha256, Publisher, Application, Service]);
            File.Move(temp, path, true);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); }
    }

    internal static InstalledImages? Load(string path)
    {
        try
        {
            if (new FileInfo(CheckedPath(path)).Length > 512) return null;
            return File.ReadAllLines(path) is [var version, { Length: 64 } hash, { Length: 64 } pin, { Length: 96 } app, { Length: 96 } svc] &&
                hash.All(char.IsAsciiHexDigitUpper) && pin.All(char.IsAsciiHexDigitUpper) &&
                app.All(char.IsAsciiHexDigit) && svc.All(char.IsAsciiHexDigit) &&
                System.Version.TryParse(version, out var number) && number.Build >= 0
                ? new(version, hash, pin, app, svc) : null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return null; }
    }

    internal static string ConnectionHash(string path, string recordPath, string applicationPath, string servicePath)
    {
        using var image = File.OpenRead(path);
        return Match(image, recordPath, applicationPath, servicePath)?.Sha256 ?? Convert.ToHexString(SHA256.HashData(image));
    }

    internal static InstalledImages? Match(FileStream image, string recordPath, string applicationPath, string servicePath)
    {
        bool app = string.Equals(image.Name, applicationPath, StringComparison.OrdinalIgnoreCase);
        if (!app && !string.Equals(image.Name, servicePath, StringComparison.OrdinalIgnoreCase)) return null;
        if (Load(recordPath) is not { } saved || PollHash.Capture(image) is not { } stamp) return null;
        return stamp == (app ? saved.Application : saved.Service) ? saved : null;
    }
}

// Installation and recovery verify the actual bytes. Routine lookups can reuse a verified digest.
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

    internal string? Previous { get; private set; }
    private string? hash;

    internal static string? Capture(FileStream file)
    {
        const int fileBasicInfo = 0, fileIdInfo = 18;
        if (!GetFileInformationByHandleEx(file.SafeFileHandle, fileBasicInfo, out BasicInfo info, Marshal.SizeOf<BasicInfo>()) ||
            !GetFileInformationByHandleEx(file.SafeFileHandle, fileIdInfo, out FileId id, Marshal.SizeOf<FileId>()) ||
            info.Changed == 0 || id.Id == Guid.Empty) return null;
        return $"{id.Volume:X16}{id.Id:N}{file.Length:X16}{info.Written:X16}{info.Changed:X16}";
    }

    internal string Read(bool force = false, string? saved = null, string? verifiedHash = null)
    {
        // Compare and, if needed, hash through the same handle. Unknown identities never match.
        using var file = File.OpenRead(path);
        var current = Capture(file);
        if (!force && current != null && hash != null && Previous == current) return hash;
        hash = !force && current != null && current == saved && verifiedHash != null
            ? verifiedHash : Convert.ToHexString(SHA256.HashData(file));
        Previous = current;
        return hash;
    }
}
