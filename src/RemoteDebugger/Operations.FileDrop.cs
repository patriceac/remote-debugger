using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class Operations
{
    private async Task<object> FileDropAsync(string operation, JsonElement args, CancellationToken ct)
    {
        if (operation is "shell.dropTarget" or "shell.selection") return await ExplorerFiles.QueryAsync(operation, args.Int("x"), args.Int("y"), ct);
        if (operation == "shell.positionDesktop") return await ExplorerFiles.PositionDesktopAsync(args.Str("directory"), args.Strings("names"), args.Int("x"), args.Int("y"), ct);
        if (operation == "files.manifest")
        {
            var paths = args.Strings("paths");
            if (paths.Length is < 1 or > 256) throw new ArgumentException("Select between 1 and 256 top-level items.");
#if RD_NATIVE_DESKTOP
            return await Task.Run(() => NativeDrop.Read(paths.Select(Resolve), ct), ct);
#else
            return await Task.Run(() => TransferTree.Read(paths.Select(Resolve), ct), ct);
#endif
        }
        string directory = ResolveAbsoluteUpload(args.Str("directory"));
        var entries = args.GetProperty("entries").Deserialize<TransferEntry[]>(Json.Options) ?? [];
        if (entries.Length is < 1 or > TransferTree.MaximumEntries) throw new ArgumentException("Invalid transfer manifest.");
#if RD_NATIVE_DESKTOP
        if (operation == "files.conflicts") return NativeDrop.Destinations(directory, entries, false, ct);
        if (operation == "files.createDirectories")
        {
            NativeDrop.Destinations(directory, entries, true, ct);
            return new { created = true };
        }
#else
        if (operation == "files.conflicts") return TransferTree.Conflicts(directory, entries, ct);
        if (operation == "files.createDirectories")
        {
            var targets = entries.Select(entry => (Entry: entry, Path: TransferTree.Destination(directory, entry.RelativePath))).ToArray();
            foreach (var item in targets.Where(item => item.Entry.Directory)) { ct.ThrowIfCancellationRequested(); Directory.CreateDirectory(item.Path); }
            return new { created = true };
        }
#endif
        throw new ArgumentException("Unknown file-drop operation.");
    }
}
