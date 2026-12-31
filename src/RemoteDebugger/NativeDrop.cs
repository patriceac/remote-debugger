#if RD_NATIVE_DESKTOP
using System.Buffers.Binary;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static unsafe class NativeDrop
{
    internal const int MaximumEntries = TransferTree.MaximumEntries;
    private delegate int CheckName(char* data, int length);
    private delegate int CheckManifest(byte* data, nuint length);
    private static readonly CheckName Name = NativeFrames.Export<CheckName>("rd_drop_name");
    private static readonly CheckManifest Validate = NativeFrames.Export<CheckManifest>("rd_drop_validate");
    private delegate int Collect(char* path, int length, int kind);
    private delegate int Context(int x, int y, int target, char* desktop, int length, Collect collect);
    private delegate int Arrange(int x, int y, char* paths, int length, Cancelled cancelled);
    private static readonly Context Explorer = NativeFrames.Export<Context>("rd_explorer_query");
    private static readonly Arrange Place = NativeFrames.Export<Arrange>("rd_explorer_position");
    private delegate int Visit(char* path, int length, char* name, int count, int folder, long size, long modified);
    private delegate int Cancelled();
    private delegate int Walk(char* path, int length, int remaining, Visit visit, Cancelled cancelled);
    private delegate int ListFolder(char* path, int length, Visit visit, Cancelled cancelled);
    private static readonly ListFolder List = NativeFrames.Export<ListFolder>("rd_drop_list");
    private delegate int Check(char* path, int length, int directory, int create);
    private delegate int Describe(char* name, int length, int directory, long size, long modified, byte* output);
    private static readonly Walk Manifest = NativeFrames.Export<Walk>("rd_drop_manifest");
    private static readonly Check CheckDestination = NativeFrames.Export<Check>("rd_drop_destination");
    private static readonly Describe Descriptor = NativeFrames.Export<Describe>("rd_drop_descriptor");

    private static void VerifyExplorer(int hr, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        if (hr == unchecked((int)0x80070057)) throw new ArgumentException("Drop point is outside the desktop.");
        if (hr == unchecked((int)0x80004005)) throw new InvalidOperationException("Drop over an Explorer folder or the Windows desktop.");
        if (hr == unchecked((int)0x800705b4)) throw new IOException("Explorer has not displayed the copied items yet.");
        Marshal.ThrowExceptionForHR(hr);
    }

    internal static ExplorerFileContext Query(string operation, int x, int y, CancellationToken ct)
    {
        DesktopCapture.RequireDesktop();
        string desktop = Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
        string? directory = null;
        bool onDesktop = false;
        var files = new List<string>();
        int Add(char* path, int length, int kind)
        {
            if (ct.IsCancellationRequested || length is < 1 or > 32767) return 1;
            string value = new(path, 0, length);
            if (kind == 2) files.Add(value);
            else { directory = value; onDesktop = kind == 1; }
            return 0;
        }
        fixed (char* root = desktop)
            VerifyExplorer(Explorer(x, y, operation == "shell.dropTarget" ? 1 : 0, root, desktop.Length, Add), ct);
        DesktopCapture.RequireDesktop();
        return new(directory ?? throw new InvalidDataException("Missing drop target."), files.ToArray(), onDesktop);
    }

    internal static void Position(string[] paths, int x, int y, CancellationToken ct)
    {
        string list = string.Join('\0', paths) + '\0';
        int Cancel()
        {
            if (ct.IsCancellationRequested) return 1;
            try { DesktopCapture.RequireDesktop(); return 0; }
            catch { return 1; }
        }
        fixed (char* p = list) VerifyExplorer(Place(x, y, p, list.Length, Cancel), ct);
    }

    private static void Verify(int result, string path)
    {
        if (result == 0) return;
        throw result switch
        {
            -1 => new IOException("Copying links or junctions is not supported: " + path),
            -2 => new IOException("A transfer can contain at most 10,000 files and folders."),
            -3 => new IOException("A file and a folder share the same destination name: " + path),
            87 => new ArgumentException("Invalid copied item name."),
            5 => new UnauthorizedAccessException("Cannot access " + path),
            _ => new IOException(new Win32Exception(result).Message + " " + path)
        };
    }

    internal static void ValidateRelativePath(string name)
    {
        fixed (char* p = name) Verify(Name(p, name?.Length ?? 0), name ?? "");
    }

    internal static string Destination(string directory, string relative)
    {
        ValidateRelativePath(relative);
        return Safety.UnderRoot(directory, relative);
    }

    internal static void ValidateManifest(List<TransferEntry> entries)
    {
        var bytes = JsonSerializer.SerializeToUtf8Bytes(entries, Json.Options);
        fixed (byte* p = bytes)
            if (Validate(p, (nuint)bytes.Length) != 0) throw new IOException("Invalid remote file manifest.");
    }

    internal static object Listing(string folder, CancellationToken ct) =>
        Read([folder], ct, listing: true).Select(entry => new {
            Name = entry.RelativePath, path = entry.SourcePath, directory = entry.Directory,
            size = entry.Directory ? (long?)null : entry.Size, modifiedUtc = entry.ModifiedUtc.UtcDateTime
        }).ToArray();

    internal static TransferEntry[] Read(IEnumerable<string> paths, CancellationToken ct, bool listing = false)
    {
        var entries = new List<TransferEntry>();
        var names = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        Exception? error = null;
        int Add(char* path, int length, char* name, int count, int folder, long size, long modified)
        {
            try
            {
                string relative = new(name, 0, count);
                if (!listing && !names.Add(relative)) throw new IOException("Selected items contain duplicate destination names.");
                entries.Add(new(new string(path, 0, length), relative, folder != 0, size, DateTime.FromFileTimeUtc(modified)));
                return 0;
            }
            catch (Exception ex) { error = ex; return 1; } // Never unwind through the native walker.
        }
        foreach (var source in paths.Select(Path.GetFullPath).Distinct(StringComparer.OrdinalIgnoreCase))
        {
            ct.ThrowIfCancellationRequested();
            fixed (char* path = source)
            {
                int Cancel() => ct.IsCancellationRequested ? 1 : 0;
                int result = listing ? List(path, source.Length, Add, Cancel) :
                    Manifest(path, source.Length, MaximumEntries - entries.Count, Add, Cancel);
                if (error != null) throw error;
                ct.ThrowIfCancellationRequested();
                Verify(result, source);
            }
        }
        if (!listing && entries.Count == 0) throw new ArgumentException("Choose at least one file or folder.");
        return entries.ToArray();
    }

    internal static string[] Destinations(string directory, TransferEntry[] entries, bool create, CancellationToken ct)
    {
        var conflicts = new List<string>();
        var folders = new List<string>();
        // Validate the entire manifest before making the first directory.
        foreach (var entry in entries)
        {
            ct.ThrowIfCancellationRequested();
            string target = Destination(directory, entry.RelativePath);
            fixed (char* path = target)
            {
                int result = CheckDestination(path, target.Length, entry.Directory ? 1 : 0, 0);
                if (result == -4) conflicts.Add(entry.RelativePath);
                else Verify(result, entry.RelativePath);
            }
            if (create && entry.Directory) folders.Add(target);
        }
        foreach (string target in folders)
        {
            ct.ThrowIfCancellationRequested();
            fixed (char* path = target) Verify(CheckDestination(path, target.Length, 1, 1), target);
        }
        return conflicts.ToArray();
    }

    internal static byte[] DescriptorBytes(TransferEntry[] entries)
    {
        if (entries.Length is < 1 or > MaximumEntries) throw new ArgumentException("Invalid file list.");
        var data = new byte[4 + entries.Length * 592];
        BinaryPrimitives.WriteInt32LittleEndian(data, entries.Length);
        fixed (byte* bytes = data)
        {
            for (int i = 0; i < entries.Length; i++)
            {
                var entry = entries[i];
                fixed (char* name = entry.RelativePath)
                    Verify(Descriptor(name, entry.RelativePath.Length, entry.Directory ? 1 : 0, entry.Size,
                        entry.ModifiedUtc.UtcDateTime.ToFileTimeUtc(), bytes + 4 + i * 592), entry.RelativePath);
            }
        }
        return data;
    }
}
#endif
