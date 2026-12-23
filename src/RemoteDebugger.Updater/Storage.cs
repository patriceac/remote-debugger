using System.Runtime.InteropServices;
using System.Text.Json;

namespace RemoteDebugger.Updater;

internal static class Paths
{
    internal static string Install => WindowsFeed.Install;
    internal static string Data => WindowsFeed.Data;
    internal static string Product => Path.GetDirectoryName(Install)!;
    internal static string Application => Path.Combine(Product, "RemoteDebugger.exe");
    internal static string Service => Path.Combine(Product, "Support", "RemoteDebugger.Support.exe");
    internal static string Configuration => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData), "RemoteDebugger", "Support", "platform.json");
    internal static string Lock => Path.Combine(Product, "support-update.lock");
}

internal static class Durable
{
    internal static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web);
    internal static void Write<T>(string path, T value) => Save(path, JsonSerializer.SerializeToUtf8Bytes(value, Json));

    internal static void Save(string path, byte[] bytes)
    {
        using (var file = File.Create(path + ".new"))
        {
            file.Write(bytes);
            file.Flush(true);
        }
        Replace(path + ".new", path);
    }

    internal static void Copy(string source, string destination)
    {
        using var input = File.OpenRead(source);
        using var output = File.Create(destination);
        input.CopyTo(output);
        output.Flush(true);
    }

    internal static void Replace(string source, string destination)
    {
        const int replaceExisting = 1, writeThrough = 8;
        if (!MoveFileEx(source, destination, replaceExisting | writeThrough))
            throw new IOException("Update write failed.", new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error()));
    }

    [DllImport("kernel32.dll", EntryPoint = "MoveFileExW", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool MoveFileEx(string source, string destination, int flags);
}
