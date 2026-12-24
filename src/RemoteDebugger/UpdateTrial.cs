using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The protected marker is readable by the desktop and by the signed-out agent.
// On the first upgrade a legacy broker launches the candidate before it exists.
internal static class UpdateTrial
{
    internal static string Marker => Path.Combine(SupportPlatformPaths.InstallDirectory, "pending-update.json");
    private static int launching = Environment.GetCommandLineArgs().Contains("--update-transaction") ? 1 : 0;
    internal static bool IsPending => Volatile.Read(ref launching) != 0 || File.Exists(Marker);
    internal static void Committed() => Volatile.Write(ref launching, 0);

    internal static void FinalizeProfile(string root)
    {
        try { InternetSettings.CommitMigration(root); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Profile cleanup deferred: " + ex.GetType().Name); }
        _ = Task.Run(() => RuntimeCache.AfterUpdate(root));
    }

    internal static void Write<T>(string path, T value)
    {
        string temp = path + ".new";
        using (var stream = new FileStream(temp, FileMode.Create, FileAccess.Write, FileShare.None, 4096, FileOptions.WriteThrough))
        {
            JsonSerializer.Serialize(stream, value, Json.Options);
            stream.Flush(true);
        }
        Replace(temp, path);
    }

    internal static void Replace(string source, string destination)
    {
        const int replaceExisting = 1, writeThrough = 8;
        if (!MoveFileEx(source, destination, replaceExisting | writeThrough))
            throw new IOException("Unable to publish update state.", new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error()));
    }

    [DllImport("kernel32.dll", EntryPoint = "MoveFileExW", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool MoveFileEx(string source, string destination, int flags);
}
