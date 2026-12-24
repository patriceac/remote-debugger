using System.Text.Json;
using System.Text.RegularExpressions;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class RuntimeCache
{
    private sealed record Bundle(string Sha256, string Name, string? Previous);
    internal static readonly string[] Libraries = ["avcodec-63.dll", "avdevice-63.dll", "avfilter-12.dll", "avformat-63.dll",
        "avutil-61.dll", "D3DCompiler_47_cor3.dll", "PenImc_cor3.dll", "PresentationNative_cor3.dll", "swresample-7.dll",
        "swscale-10.dll", "vcruntime140_cor3.dll", "wpfgfx_cor3.dll"];

    internal static void AfterUpdate(string? root)
    {
        using var background = BackgroundWork.ForThread();
        try
        {
            bool service = root == null;
            string executable = service ? SupportPlatformPaths.ServiceExecutable : SupportPlatformPaths.ApplicationExecutable;
            if (UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending) ||
                !string.Equals(Environment.ProcessPath, executable, StringComparison.OrdinalIgnoreCase) ||
                AppContext.GetData("NATIVE_DLL_SEARCH_DIRECTORIES") is not string paths) return;
            // Never scan user-writable Temp as SYSTEM. Only the service's own private extraction is eligible.
            if (service)
            {
                using var identity = System.Security.Principal.WindowsIdentity.GetCurrent();
                if (Environment.UserInteractive || !identity.IsSystem) return;
            }
            else if (!Environment.UserInteractive || Native.IsElevated()) return;
            string journal = Path.Combine(WindowsFeed.Install, "installed.json");
            if (!File.Exists(journal)) return;
            var installed = JsonSerializer.Deserialize<JsonElement>(File.ReadAllBytes(journal));
            string hash = installed.Str("sha256");
            string temp = service ? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "SystemTemp") : Path.GetTempPath();
            string cache = Path.Combine(temp, ".net", Path.GetFileNameWithoutExtension(executable));
            var active = FindActive(paths, cache);
            if (active == null) return;
            PrivilegedPathSafety.RequireUnderNonReparseRoot(active.FullName, Path.GetPathRoot(cache)!);
            string index = Path.Combine(root ?? WindowsFeed.Data, "runtime-cache.json");
            if (service) PrivilegedPathSafety.RequireUnderNonReparseRoot(index, SupportPlatformPaths.ProductDirectory);
            // Only a new extraction needs the expensive verification and cleanup.
            if (File.Exists(index) && JsonSerializer.Deserialize<Bundle>(File.ReadAllBytes(index), Json.Options)
                is { } known && known.Sha256 == hash && known.Name == active.Name) return;
            if (hash != ExecutableIdentity.Sha256) return;
            Prune(active, index, hash, installed.GetProperty("hashes")[service ? 1 : 0].GetString());
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Runtime cleanup deferred: " + ex.GetType().Name); }
    }

    // The single-file host lists its extraction directory both with and without a trailing slash.
    internal static DirectoryInfo? FindActive(string paths, string cache) =>
        paths.Split(Path.PathSeparator, StringSplitOptions.RemoveEmptyEntries)
            .Select(p => new DirectoryInfo(Path.TrimEndingDirectorySeparator(p)))
            .DistinctBy(d => d.FullName, StringComparer.OrdinalIgnoreCase)
            .SingleOrDefault(d => string.Equals(d.Parent?.FullName, cache, StringComparison.OrdinalIgnoreCase));

    internal static void Prune(DirectoryInfo active, string? index, string hash, string? rollback)
    {
        static bool BundleDir(DirectoryInfo d) => !d.Attributes.HasFlag(FileAttributes.ReparsePoint) &&
            Regex.IsMatch(d.Name, @"\A[A-Za-z0-9_+]{31}=\z");
        if (!BundleDir(active) || string.IsNullOrEmpty(rollback)) return;
        var old = File.Exists(index) ? JsonSerializer.Deserialize<Bundle>(File.ReadAllBytes(index), Json.Options) : null;
        string? previous = old?.Sha256 == rollback ? old.Name : old?.Sha256 == hash ? old.Previous : null;
        var current = new Bundle(hash, active.Name, previous);
        if (index != null && old != current) UpdateTrial.Write(index, current);
        var older = active.Parent!.EnumerateDirectories().Where(d => BundleDir(d) && d.CreationTimeUtc < active.CreationTimeUtc)
            .OrderByDescending(d => d.CreationTimeUtc);
        // The first upgrade has no bundle index. Keep the newest previous extraction as well.
        foreach (var dir in older.Skip(1))
        {
            if (string.Equals(dir.Name, previous, StringComparison.OrdinalIgnoreCase)) continue;
            try
            {
                var files = dir.GetFileSystemInfos();
                if (files.Length != Libraries.Length || files.Any(f => f is not FileInfo dll || !Libraries.Contains(dll.Name) ||
                    dll.Attributes.HasFlag(FileAttributes.ReparsePoint) || dll.Length != new FileInfo(Path.Combine(active.FullName, dll.Name)).Length)) continue;
                foreach (var file in files)
                    using (File.Open(file.FullName, FileMode.Open, FileAccess.ReadWrite, FileShare.None)) { }
                foreach (var file in files) file.Delete();
                dir.Delete();
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        }
    }
}
