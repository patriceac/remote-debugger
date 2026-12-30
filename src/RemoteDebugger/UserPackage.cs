#if !RD_NATIVE_DESKTOP
using System.Diagnostics;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using Microsoft.Win32;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Adding a product requires a reviewed profile with its own publisher, fixed
// installer contract and activation check. An order can never specify a command.
internal sealed record UserPackage(string Product, string Version, string Sha256, int Size, string GameSha256,
    string LauncherSha256, string Certificate, string Signature)
{
    internal const int ChunkSize = 16 * 1024 * 1024;
    internal const string Publisher = "8B2FC588CD2677573D05D5DD59408D25DD1587232559FED51C5C1FFBB5557FB0";
    private const string ProductName = "Solitaire Collection";
    private const string Uninstall = @"Software\Microsoft\Windows\CurrentVersion\Uninstall\{A8CD70C5-78A3-48B6-A13D-F249CB48D7E1}_is1";
    internal static string SetupLanguage()
    {
        using var key = Registry.CurrentUser.OpenSubKey(Uninstall);
        if (key?.GetValue("Inno Setup: Language") is string saved && saved is "english" or "french" or "spanish") return saved;
        return System.Globalization.CultureInfo.CurrentUICulture.TwoLetterISOLanguageName switch
        { "fr" => "french", "es" => "spanish", _ => "english" };
    }

    internal static string AppRoot => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Programs", ProductName);

    internal static UserPackage Parse(byte[] bytes, MaintenanceOrder? order = null)
    {
        if (bytes.Length is 0 or > 16384) throw new InvalidDataException("Invalid package metadata.");
        var p = JsonSerializer.Deserialize<UserPackage>(bytes, Json.Options) ?? throw new InvalidDataException();
        if (p.Product != MaintenanceOrder.Solitaire || !MaintenanceOrder.Release(p.Version) ||
            new Version(p.Version) < new Version(1, 4, 0) || p.Size is <= 0 or > 32 * ChunkSize ||
            !MaintenanceOrder.Hash(p.Sha256) || !MaintenanceOrder.Hash(p.GameSha256) || !MaintenanceOrder.Hash(p.LauncherSha256) ||
            p.Signature is not { Length: > 0 and <= 1024 } || p.Certificate is not { Length: > 0 and <= 8192 } ||
            (order != null && (!order.IsSoftware || p.Product != order.PackageId || p.Version != order.Version || p.Sha256 != order.Sha256)))
            throw new InvalidDataException("Unexpected application release.");
        byte[] der = Convert.FromBase64String(p.Certificate);
        if (Convert.ToHexString(SHA256.HashData(der)) != Publisher) throw new CryptographicException("Unrecognized application publisher.");
        using var cert = new X509Certificate2(der);
        using var key = cert.GetRSAPublicKey() ?? throw new CryptographicException();
        var message = FormattableString.Invariant(
            $"RemoteDebugger.Software.v1|{p.Product}|{p.Version}|{p.Sha256}|{p.Size}|{p.GameSha256}|{p.LauncherSha256}");
        if (!key.VerifyData(Encoding.UTF8.GetBytes(message), Convert.FromBase64String(p.Signature),
            HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1)) throw new CryptographicException("Invalid application manifest.");
        return p;
    }

    private void VerifyFile(string path, string expected, string description)
    {
        using var file = File.OpenRead(path);
        if (file.Length is <= 0 or > ExecutableSnapshot.MaximumSize || Convert.ToHexString(SHA256.HashData(file)) != expected)
            throw new InvalidDataException("Unexpected application bytes.");
        AuthenticodeVerifier.VerifyPinnedTrusted(path, Publisher);
        var info = FileVersionInfo.GetVersionInfo(path);
        if (info.ProductName?.Trim() != ProductName || info.FileDescription?.Trim() != description ||
            info.ProductVersion?.Trim() != Version)
            throw new InvalidDataException("Unexpected application or version.");
    }

    internal void VerifyInstaller(string path)
    {
        if (new FileInfo(path).Length != Size) throw new InvalidDataException("Incomplete software download.");
        VerifyFile(path, Sha256, ProductName + " Setup");
    }

    internal void ResumeActivation()
    {
        string helper = PrivilegedPathSafety.RequireUnderNonReparseRoot(Path.Combine(AppRoot, "versions", Version, "Activate.exe"),
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData));
        using var held = File.OpenRead(helper);
        VerifyFile(helper, LauncherSha256, ProductName + " Launcher");
        // The helper serializes retries and rechecks the pending selection.
        using var worker = Process.Start(new ProcessStartInfo(helper)
            { UseShellExecute = false, ArgumentList = { "--finish" }, WorkingDirectory = Path.GetDirectoryName(helper)! });
    }

    internal sealed record Selection(string Version, string Sha256, bool Confirmed, bool LauncherPending);
    internal SoftwareExit? Installed(bool inspect)
    {
        using var key = Registry.CurrentUser.OpenSubKey(Uninstall);
        string? version = key?.GetValue("DisplayVersion") as string;
        if (key != null && (key.GetValue("InstallLocation") is not string location ||
            !string.Equals(Path.TrimEndingDirectorySeparator(location), AppRoot, StringComparison.OrdinalIgnoreCase) ||
            !MaintenanceOrder.Release(version))) throw new InvalidDataException("Unrecognized Solitaire installation.");
        return CheckSelection(AppRoot, version, inspect);
    }

    internal SoftwareExit? CheckSelection(string root, string? registered, bool inspect)
    {
        var requested = new Version(Version);
        if (registered != null && new Version(registered) > requested) return SoftwareExit.Superseded;
        var marker = new FileInfo(Path.Combine(root, "current.json"));
        if (!marker.Exists)
        {
            if (inspect || registered == Version) return SoftwareExit.Failed;
            return null; // Fresh install, or the pre-launcher 1.3.0 installation.
        }
        if (marker.Length > 16384) throw new InvalidDataException();
        var selection = JsonSerializer.Deserialize<Selection>(File.ReadAllBytes(marker.FullName), Json.Options)
            ?? throw new InvalidDataException("Empty Solitaire selection.");
        if (!MaintenanceOrder.Release(selection.Version)) throw new InvalidDataException("Invalid installed version.");
        if (new Version(selection.Version) > requested) return SoftwareExit.Superseded;
        if (selection.Version != Version) return inspect || registered == Version ? SoftwareExit.Reverted : null;
        if (selection.Sha256 != GameSha256 || registered != Version) throw new InvalidDataException("Incomplete Solitaire installation.");
        const string exe = "SolitaireCollection.exe";
        VerifyFile(Path.Combine(root, "versions", Version, exe), GameSha256, ProductName);
        if (selection.LauncherPending) return SoftwareExit.LauncherPending;
        VerifyFile(Path.Combine(root, exe), LauncherSha256, ProductName + " Launcher");
        return selection.Confirmed ? SoftwareExit.Installed : SoftwareExit.PendingActivation;
    }
}
#endif
