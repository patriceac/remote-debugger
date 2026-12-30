using System.Runtime.InteropServices;
using System.Security.Principal;
#if RD_NATIVE_DESKTOP
using System.Text;
#else
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;
using System.Text.Json;
using System.Text.RegularExpressions;
#endif
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class RuntimeCache
{
#if RD_NATIVE_DESKTOP
    private delegate int Cleanup(int temp, byte[] name, int nameLength, byte[] hash, int hashLength);
#else
    private const string Key = @"HKEY_LOCAL_MACHINE\SOFTWARE\RemoteDebugger";
    private const string Value = "RuntimeCache";
    internal sealed record Sweep(int Removed, long Bytes, int Remaining);
    private sealed record Bundle(string Sha256, string Name, string? Previous, Sweep System, Sweep Users);
    // The service no longer needs to unpack FFmpeg. Recognize older full bundles as well.
    internal static readonly Dictionary<string, long> CodecSizes = new()
    {
        ["avcodec-63.dll"] = 118445056, ["avdevice-63.dll"] = 4048384, ["avfilter-12.dll"] = 36683264,
        ["avformat-63.dll"] = 23643648, ["avutil-61.dll"] = 3030528, ["swresample-7.dll"] = 738816, ["swscale-10.dll"] = 2370048
    };
    internal static readonly string[] Libraries = [.. CodecSizes.Keys, "D3DCompiler_47_cor3.dll", "PenImc_cor3.dll",
        "PresentationNative_cor3.dll", "vcruntime140_cor3.dll", "wpfgfx_cor3.dll"];
#endif

    // The single-file host lists its extraction directory both with and without a trailing slash.
    internal static DirectoryInfo? FindActive(string paths, string cache) =>
        paths.Split(Path.PathSeparator, StringSplitOptions.RemoveEmptyEntries)
            .Select(p => new DirectoryInfo(Path.TrimEndingDirectorySeparator(p)))
            .DistinctBy(d => d.FullName, StringComparer.OrdinalIgnoreCase)
            .SingleOrDefault(d => string.Equals(d.Parent?.FullName, cache, StringComparison.OrdinalIgnoreCase));

    internal static void AfterCommit()
    {
        using var background = BackgroundWork.ForThread();
        try
        {
            using var identity = WindowsIdentity.GetCurrent();
            if (Environment.UserInteractive || !identity.IsSystem || UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending) ||
                !string.Equals(Environment.ProcessPath, SupportPlatformPaths.ServiceExecutable, StringComparison.OrdinalIgnoreCase) ||
                AppContext.GetData("NATIVE_DLL_SEARCH_DIRECTORIES") is not string paths) return;
            string windows = Environment.GetFolderPath(Environment.SpecialFolder.Windows);
            string[] temps = [Path.Combine(windows, "SystemTemp"), Path.Combine(windows, "Temp")];
            DirectoryInfo? active = null;
            int temp = 0;
            for (; temp < temps.Length; temp++)
                if ((active = FindActive(paths, Path.Combine(temps[temp], ".net", "RemoteDebugger.Support"))) != null) break;
            if (active == null) return;
            PrivilegedPathSafety.RequireUnderNonReparseRoot(active.FullName, active.Root.FullName);
            // The installed application and service are byte-identical single-file bundles.
            string app = SupportPlatformPaths.ApplicationExecutable, hash = ExecutableIdentity.Sha256;
            if (InstalledImages.ConnectionHash(app, InstalledImages.RecordPath, app, SupportPlatformPaths.ServiceExecutable) != hash) return;
#if RD_NATIVE_DESKTOP
            // Only pass the verified host's extraction ID, never a caller-selected filesystem root.
            var cleanup = Marshal.GetDelegateForFunctionPointer<Cleanup>(
                NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_runtime_cache_after_commit"));
            byte[] name = Encoding.UTF8.GetBytes(active.Name), digest = Encoding.UTF8.GetBytes(hash);
            if (cleanup(temp, name, name.Length, digest, digest.Length) != 1) throw new IOException();
#else
            var old = Registry.GetValue(Key, Value, null) is string json ? JsonSerializer.Deserialize<Bundle>(json, Json.Options) : null;
            string? previous = old?.Name == active.Name ? old.Previous : old?.Name;
            var system = SweepTemps(active, temps, previous);
            var users = SweepTemps(active, ProfileTemps(), previous);
            // Record only bundle IDs and aggregate counts, never account names or paths.
            Registry.SetValue(Key, Value, JsonSerializer.Serialize(new Bundle(hash, active.Name, previous, system, users), Json.Options));
#endif
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Runtime cleanup deferred: " + ex.GetType().Name); }
    }

#if !RD_NATIVE_DESKTOP
    private static IEnumerable<string> ProfileTemps()
    {
        // ProfileList includes signed-out users. Never accept a TEMP path from a user-controlled hive.
        using var profiles = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList");
        if (profiles == null) yield break;
        foreach (string sid in profiles.GetSubKeyNames())
        {
            if (!Regex.IsMatch(sid, @"\AS-1-(?:\d+-)+\d+\z")) continue;
            using var key = profiles.OpenSubKey(sid);
            if (key?.GetValue("ProfileImagePath") is string profile && Regex.IsMatch(profile, @"\A[A-Za-z]:\\") &&
                new DriveInfo(profile[..3]).DriveType == DriveType.Fixed)
                yield return Path.Combine(profile, @"AppData\Local\Temp");
        }
    }

    internal static Sweep SweepTemps(DirectoryInfo active, IEnumerable<string> temps, string? previous)
    {
        int removed = 0, remaining = 0;
        long bytes = 0;
        foreach (string temp in temps.Distinct(StringComparer.OrdinalIgnoreCase))
        foreach (string product in new[] { "RemoteDebugger", "RemoteDebugger.Support" })
        {
            try
            {
                var sweep = Prune(active, new DirectoryInfo(Path.Combine(temp, ".net", product)), previous);
                removed += sweep.Removed;
                bytes += sweep.Bytes;
                remaining += sweep.Remaining;
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        }
        return new(removed, bytes, remaining);
    }

    internal static Sweep Prune(DirectoryInfo active, DirectoryInfo cache, string? previous)
    {
        static bool BundleDir(DirectoryInfo d) => !d.Attributes.HasFlag(FileAttributes.ReparsePoint) &&
            Regex.IsMatch(d.Name, @"\A[A-Za-z0-9_+]{31}=\z");
        if (!BundleDir(active)) return new(0, 0, 0);
        // Keep every directory open without write/delete sharing. A user must not be able to
        // substitute a junction or rename an ancestor between validation and SYSTEM deletion.
        using var chain = new Pins();
        var ancestors = new Stack<string>();
        for (var d = cache; d.Parent != null; d = d.Parent) ancestors.Push(d.FullName);
        foreach (var path in ancestors) chain.Open(path);
        var sizes = Libraries.ToDictionary(name => name, name =>
        {
            var file = new FileInfo(Path.Combine(active.FullName, name));
            return file.Exists ? file.Length : CodecSizes[name];
        });
        var dirs = cache.GetDirectories().Where(BundleDir).OrderByDescending(d => d.CreationTimeUtc).ToArray();
        var current = dirs.FirstOrDefault(d => d.Name == active.Name) ?? active;
        var older = dirs.Where(d => d.Name != active.Name && d.CreationTimeUtc < current.CreationTimeUtc).ToArray();
        // On first use the previous ID is unknown. Keep the newest previous extraction for rollback.
        string? keep = older.FirstOrDefault(d => d.Name == previous)?.Name ?? older.FirstOrDefault()?.Name;
        int removed = 0;
        long bytes = 0;
        foreach (var dir in older)
        {
            if (dir.Name == keep) continue;
            try
            {
                using var bundle = new Pins();
                bundle.Open(dir.FullName, delete: true);
                var files = dir.GetFileSystemInfos();
                if (files.Length > sizes.Count || files.Any(f => f is not FileInfo || !sizes.ContainsKey(f.Name))) continue;
                foreach (var file in files) bundle.Open(file.FullName, delete: true, length: sizes[file.Name]);
                bundle.Delete();
                removed++;
                bytes += files.Sum(file => sizes[file.Name]);
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        }
        return new(removed, bytes, dirs.Length - removed);
    }

    private sealed class Pins : IDisposable
    {
        private readonly Stack<SafeFileHandle> handles = new();
        [StructLayout(LayoutKind.Sequential, Pack = 4)]
        private struct Info
        {
            public FileAttributes Attributes;
            public long Created, Accessed, Written;
            public uint Volume, High, Low, Links;
            public long Id;
        }
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        private static extern SafeFileHandle CreateFile(string path, uint access, FileShare share, IntPtr security, FileMode mode, uint flags, IntPtr template);
        [DllImport("kernel32.dll")]
        private static extern bool GetFileInformationByHandle(SafeFileHandle file, out Info info);
        [DllImport("kernel32.dll")]
        private static extern bool SetFileInformationByHandle(SafeFileHandle file, int kind, ref int value, uint size);

        public void Open(string path, bool delete = false, long? length = null)
        {
            const uint readAttributes = 0x80, deleteAccess = 0x10000, openReparsePoint = 0x200000, backupSemantics = 0x2000000;
            var handle = CreateFile(path, readAttributes | (delete ? deleteAccess : 0), length == null ? FileShare.Read : FileShare.None,
                IntPtr.Zero, FileMode.Open, openReparsePoint | backupSemantics, IntPtr.Zero);
            handles.Push(handle);
            if (handle.IsInvalid || !GetFileInformationByHandle(handle, out var info) || info.Attributes.HasFlag(FileAttributes.ReparsePoint) ||
                info.Attributes.HasFlag(FileAttributes.Directory) != (length == null) ||
                length != null && (info.Links != 1 || ((long)info.High << 32 | info.Low) != length)) throw new IOException();
        }

        public void Delete()
        {
            // Validate and exclusively open the entire set before deleting by handle, directory last.
            int delete = 1;
            while (handles.TryPop(out var handle))
                using (handle)
                    if (!SetFileInformationByHandle(handle, 4 /* FileDispositionInfo */, ref delete, sizeof(int))) throw new IOException();
        }

        public void Dispose() { foreach (var handle in handles) handle.Dispose(); }
    }
#endif
}
