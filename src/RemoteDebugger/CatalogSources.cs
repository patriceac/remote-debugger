#if !RD_NATIVE_DESKTOP
using System.Diagnostics;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Text.RegularExpressions;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class CatalogSources
{
    internal static async Task<WingetResult[]> SearchAsync(string query, CancellationToken ct)
    {
        query = query.Trim();
        if (query.Length is < 2 or > 100 || query[0] == '-' || query.Any(char.IsControl))
            throw new ArgumentException("Enter an application name or package ID.");
        var response = await WingetAsync(["search", "--query", query, "--count", "30"], ct);
        return ParseSearch(response);
    }

    internal static WingetResult[] ParseSearch(string output)
    {
        var lines = output.Split(['\r', '\n'], StringSplitOptions.RemoveEmptyEntries);
        int start = Array.FindIndex(lines, line => line.Length > 10 && line.All(c => c == '-'));
        if (start <= 0) return [];
        string header = lines[start - 1];
        int id = header.IndexOf("Id", StringComparison.Ordinal), version = header.IndexOf("Version", StringComparison.Ordinal);
        if (id <= 0 || version <= id) return [];
        List<WingetResult> results = [];
        foreach (string line in lines.Skip(start + 1))
        {
            if (line.Length <= version) continue;
            string name = line[..id].Trim(), package = line[id..version].Trim();
            string selected = line[version..].Split(' ', StringSplitOptions.RemoveEmptyEntries).FirstOrDefault() ?? "";
            if (name.Length != 0 && MaintenanceOrder.Label(package, 128) && MaintenanceOrder.Label(selected, 48))
                results.Add(new(name, package, selected));
        }
        return results.ToArray();
    }

    internal static Task<CatalogCandidate> InspectAsync(string file, CancellationToken ct) =>
        Task.Run(() => Inspect(file, null, null, null), ct);

    internal static async Task<CatalogCandidate> DownloadAsync(WingetResult result, CancellationToken ct)
    {
        if (!MaintenanceOrder.Label(result.Id, 128) || !MaintenanceOrder.Label(result.Version, 48))
            throw new ArgumentException("Select an exact package and version.");
        string[] match = ["--id", result.Id, "--exact", "--version", result.Version, "--scope", "user", "--architecture", "x64"];
        string info = await WingetAsync(["show", .. match], ct).ConfigureAwait(false);
        var digest = Regex.Match(info, @"(?im)^\s*Installer SHA256:\s*([a-f0-9]{64})\s*$");
        if (!digest.Success || Regex.IsMatch(info, @"(?im)^\s*Offline Distribution Supported:\s*false"))
            throw new InvalidDataException("This version has no verifiable offline installer for the current user.");
        var folder = Directory.CreateTempSubdirectory("rd-winget-");
        try
        {
            await WingetAsync(["download", .. match, "--skip-dependencies", "--download-directory", folder.FullName], ct)
                .ConfigureAwait(false);
            string[] files = Directory.GetFiles(folder.FullName).Where(f =>
                Path.GetExtension(f).ToLowerInvariant() is ".exe" or ".msi" or ".msix").ToArray();
            if (files.Length != 1) throw new InvalidDataException("Select a single supported per-user installer.");
            return Inspect(files[0], result, digest.Groups[1].Value.ToUpperInvariant(), folder);
        }
        catch { DiscardDownload(folder); throw; }
    }

    private static CatalogCandidate Inspect(string path, WingetResult? source, string? expected, DirectoryInfo? download)
    {
        string file = Path.GetFullPath(path);
        using var held = File.OpenRead(file);
        if (held.Length is <= 0 or > CatalogEntry.MaximumSize || File.GetAttributes(file).HasFlag(FileAttributes.ReparsePoint))
            throw new InvalidDataException("Select a regular installer of up to 512 MiB.");
        string hash = Convert.ToHexString(SHA256.HashData(held));
        if (expected != null && expected != hash) throw new InvalidDataException("WinGet installer hash mismatch.");
        var image = InstallerProfile.Read(file, source != null);
        var entry = new CatalogEntry("app-" + hash.ToLowerInvariant(), image.Name, source?.Version ?? image.Version,
            image.Kind, source == null ? "file" : "winget", source?.Id ?? "", image.Publisher, image.Pin, hash, (int)held.Length, "");
        _ = entry.Message();
        return new(entry, file, download);
    }

    internal static void DiscardDownload(DirectoryInfo folder)
    {
        if (!string.Equals(folder.Parent?.FullName, Path.TrimEndingDirectorySeparator(Path.GetTempPath()), StringComparison.OrdinalIgnoreCase) ||
            !folder.Name.StartsWith("rd-winget-", StringComparison.Ordinal) || !folder.Exists || folder.LinkTarget != null) return;
        try { folder.Delete(true); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { Trace.WriteLine(ex.GetType().Name); }
    }

    private static async Task<string> WingetAsync(string[] arguments, CancellationToken ct)
    {
        using var user = WindowsIdentity.GetCurrent();
        if (!UserSoftware.StandardUser(user)) throw new UnauthorizedAccessException("Open Remote Debugger as a standard user.");
        var path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), @"Microsoft\WindowsApps\winget.exe");
        var start = new ProcessStartInfo(path)
        {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8, RedirectStandardInput = true
        };
        foreach (var argument in arguments.Concat(["--source", "winget", "--disable-interactivity", "--output-locale", "en-US"]))
            start.ArgumentList.Add(argument);
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromMinutes(arguments[0] == "download" ? 10 : 1));
        using var process = Process.Start(start) ?? throw new InvalidOperationException("Windows Package Manager is unavailable.");
        process.StandardInput.Close();
        var output = process.StandardOutput.ReadToEndAsync(timeout.Token);
        var errors = process.StandardError.ReadToEndAsync(timeout.Token);
        try { await process.WaitForExitAsync(timeout.Token).ConfigureAwait(false); }
        catch (OperationCanceledException)
        {
            if (!process.HasExited) process.Kill();
            throw;
        }
        await Task.WhenAll(output, errors).ConfigureAwait(false);
        if (process.ExitCode == 0) return await output;
        if (arguments[0] == "search" && (uint)process.ExitCode == 0x8A150014) return "";
        throw new InvalidOperationException($"WinGet could not {arguments[0]} this package in user scope (0x{process.ExitCode:X8}).");
    }
}
#endif
