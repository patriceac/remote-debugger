#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The catalog UI only reads metadata. The signed worker verifies and installs directly in Rust.
internal sealed record InstallerProfile(string Kind, string Name, string Version, string Publisher, string Pin)
{
    private delegate int Inspect([MarshalAs(UnmanagedType.LPWStr)] string path, nuint length, int winget,
        [Out] byte[] output, nuint capacity);

    internal static InstallerProfile Read(string file, bool winget)
    {
        var buffer = new byte[8192];
        int length = NativeFrames.Export<Inspect>("rd_installer_profile")(file, (nuint)file.Length, winget ? 1 : 0,
            buffer, (nuint)buffer.Length);
        return length switch
        {
            -2 => throw new UnauthorizedAccessException("Windows could not verify the installer publisher."),
            -3 => throw new InvalidDataException("Use the Remote Debugger tab for this publisher."),
            <= 0 => throw new InvalidDataException("No verified silent per-user mode. Try the user version in WinGet."),
            _ => JsonSerializer.Deserialize<InstallerProfile>(buffer.AsSpan(0, length), Json.Options)
                ?? throw new InvalidDataException("Invalid installer metadata.")
        };
    }
}
#else
using System.Diagnostics;
using System.IO.Compression;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Xml;
using System.Xml.Linq;
using Microsoft.Win32;
using RemoteDebugger.Core;
using Windows.Management.Deployment;

namespace RemoteDebugger;

// Reviewed, fixed installation modes only. The catalog cannot supply switches,
// choose a program on the receiving PC or call the system repair mechanism.
internal sealed record InstallerProfile(string Kind, string Name, string Version, string Publisher, string Pin)
{
    internal static InstallerProfile Read(string file, bool winget)
    {
        string extension = Path.GetExtension(file).ToLowerInvariant();
        if (extension is not (".exe" or ".msi" or ".msix")) throw new InvalidDataException("Choose an EXE, MSI or MSIX installer.");
        using var held = File.OpenRead(file);
        using var signer = Signer(file, extension);
        string pin = signer.GetCertHashString(HashAlgorithmName.SHA256);
        string publisher = signer.GetNameInfo(X509NameType.SimpleName, false).Trim();
        if (pin == "772169E21DEBE5D4E39D74BE04F168038C539552844CA06F86766A5FAEAD36EC")
            throw new InvalidDataException("Use the Remote Debugger tab for this publisher.");
        var metadata = extension switch
        {
            ".msix" => ReadMsix(held),
            ".msi" => ReadMsi(file),
            _ => ReadExe(file, held, winget)
        };
        return new(metadata.Kind, metadata.Name, metadata.Version, publisher, pin);
    }

    private static X509Certificate2 Signer(string file, string extension)
    {
        try { return AuthenticodeVerifier.CatalogSigner(file); }
        catch (UnauthorizedAccessException) when (extension == ".exe")
        {
            // Personally signed PE releases can be approved by exact leaf pin in
            // the signed catalog, never by publisher display name alone.
            var checkedImage = AuthenticodeVerifier.InspectForEnrollment(file);
            var certificate = new X509Certificate2(X509Certificate.CreateFromSignedFile(file));
            if (certificate.GetCertHashString(HashAlgorithmName.SHA256) == checkedImage.SignerThumbprint) return certificate;
            certificate.Dispose();
            throw;
        }
    }

    internal static void Verify(string path, CatalogEntry entry)
    {
        using var held = File.OpenRead(path);
        if (held.Length != entry.Size || Convert.ToHexString(SHA256.HashData(held)) != entry.Sha256)
            throw new InvalidDataException("Catalog installer digest mismatch.");
        var actual = Read(path, entry.Source == "winget");
        if (actual.Kind != entry.Kind || actual.Pin != entry.PublisherSha256 || actual.Name != entry.Name ||
            entry.Source == "file" && actual.Version != entry.Version)
            throw new InvalidDataException("The selected installer has changed.");
    }

    private static (string Kind, string Name, string Version) ReadExe(string file, FileStream held, bool winget)
    {
        var info = FileVersionInfo.GetVersionInfo(file);
        string name = info.ProductName?.Trim() ?? "", version = info.ProductVersion?.Trim() ?? "";
        if (!MaintenanceOrder.Label(version, 48)) version = $"{info.FileMajorPart}.{info.FileMinorPart}.{info.FileBuildPart}.{info.FilePrivatePart}";
        byte[] header = new byte[Math.Min(held.Length, 8 * 1024 * 1024)];
        held.ReadExactly(header);
        if (!HasUserManifest(file)) throw new InvalidDataException("This installer cannot be run as the signed-in user.");
        if (header.AsSpan().IndexOf("Inno Setup Setup Data"u8) >= 0 &&
            (InnoScope.InspectCurrentUser(file) ?? winget)) return ("inno", name, version);
        if (winget && header.AsSpan().IndexOf("NullsoftInst"u8) >= 0) return ("nsis", name, version);
        throw new InvalidDataException("No verified silent per-user mode. Try the user version in WinGet.");
    }

    private static bool HasUserManifest(string file)
    {
        // Map resources as data only. No installer code is loaded or invoked.
        nint module = LoadLibraryExW(file, 0, 0x22);
        if (module == 0) return false;
        try
        {
            nint resource = FindResourceW(module, 1, 24);
            uint size = SizeofResource(module, resource);
            if (resource == 0 || size is 0 or > 262144) return false;
            nint pointer = LockResource(LoadResource(module, resource));
            if (pointer == 0) return false;
            var bytes = new byte[size];
            Marshal.Copy(pointer, bytes, 0, bytes.Length);
            using var stream = new MemoryStream(bytes);
            var level = Xml(stream).Descendants().SingleOrDefault(e => e.Name.LocalName == "requestedExecutionLevel");
            return (string?)level?.Attribute("level") == "asInvoker" && (string?)level.Attribute("uiAccess") is null or "false";
        }
        finally { FreeLibrary(module); }
    }

    private static XDocument Xml(Stream stream)
    {
        using var reader = XmlReader.Create(stream, new XmlReaderSettings
            { DtdProcessing = DtdProcessing.Prohibit, XmlResolver = null, MaxCharactersInDocument = 1024 * 1024 });
        return XDocument.Load(reader);
    }

    private static (string Kind, string Name, string Version) ReadMsix(FileStream package)
    {
        using var zip = new ZipArchive(package, ZipArchiveMode.Read, true);
        using var manifest = zip.GetEntry("AppxManifest.xml")?.Open() ?? throw new InvalidDataException("Missing MSIX manifest.");
        var xml = Xml(manifest);
        var identity = xml.Root?.Elements().SingleOrDefault(e => e.Name.LocalName == "Identity") ?? throw new InvalidDataException();
        string? title = xml.Descendants().FirstOrDefault(n => n.Name.LocalName == "DisplayName")?.Value;
        if (string.IsNullOrEmpty(title) || title.StartsWith("ms-resource:", StringComparison.OrdinalIgnoreCase))
            title = (string?)identity.Attribute("Name");
        if (xml.Descendants().Any(n => (string?)n.Attribute("Name") is "allowElevation" or "packagedServices"))
            throw new InvalidDataException("This package requires additional privileges.");
        return ("msix", title ?? "", (string?)identity.Attribute("Version") ?? "");
    }

    private static (string Kind, string Name, string Version) ReadMsi(string file)
    {
        if (MsiOpenDatabaseW(file, 0, out uint db) != 0) throw new InvalidDataException("Invalid Windows Installer database.");
        try
        {
            string Property(string property)
            {
                if (MsiDatabaseOpenViewW(db, "SELECT `Value` FROM `Property` WHERE `Property`='" + property + "'", out uint view) != 0)
                    throw new InvalidDataException();
                try
                {
                    if (MsiViewExecute(view, 0) != 0) throw new InvalidDataException();
                    uint code = MsiViewFetch(view, out uint record);
                    if (code == 259) return "";
                    if (code != 0) throw new InvalidDataException();
                    try
                    {
                        var value = new StringBuilder(512);
                        uint length = (uint)value.Capacity;
                        if (MsiRecordGetStringW(record, 1, value, ref length) != 0) throw new InvalidDataException();
                        return value.ToString();
                    }
                    finally { MsiCloseHandle(record); }
                }
                finally { MsiCloseHandle(view); }
            }
            if (Property("ALLUSERS") is not ("" or "2"))
                throw new InvalidDataException("This MSI requires a machine-wide install.");
            return ("msi", Property("ProductName"), Property("ProductVersion"));
        }
        finally { MsiCloseHandle(db); }
    }

    private static bool InUse(string name)
    {
        var roots = new List<string>();
        using var uninstall = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Uninstall");
        foreach (string key in uninstall?.GetSubKeyNames() ?? [])
        {
            using var app = uninstall!.OpenSubKey(key);
            if (app?.GetValue("DisplayName") is string title && title.StartsWith(name, StringComparison.OrdinalIgnoreCase) &&
                app.GetValue("InstallLocation") is string root && Path.IsPathFullyQualified(root))
                roots.Add(Path.TrimEndingDirectorySeparator(root) + Path.DirectorySeparatorChar);
        }
        using var self = Process.GetCurrentProcess();
        foreach (var process in Process.GetProcesses())
        using (process)
        {
            try
            {
                if (process.SessionId == self.SessionId && (process.ProcessName.Equals(name, StringComparison.OrdinalIgnoreCase) ||
                    roots.Count != 0 && process.MainModule?.FileName is string path &&
                    roots.Any(root => path.StartsWith(root, StringComparison.OrdinalIgnoreCase)))) return true;
            }
            catch (Exception ex) when (ex is InvalidOperationException or System.ComponentModel.Win32Exception) { }
        }
        return false;
    }

    internal static async Task<SoftwareExit> InstallAsync(CatalogEntry entry, string file, Func<bool> current)
    {
        if (entry.Kind == "msix")
        {
            if (!OperatingSystem.IsWindowsVersionAtLeast(10, 0, 10240)) return SoftwareExit.Failed;
            if (!current()) return SoftwareExit.NoUser;
            try
            {
                var result = await new PackageManager().AddPackageAsync(new Uri(file), null, DeploymentOptions.None);
                return result.ExtendedErrorCode == null ? SoftwareExit.Installed : SoftwareExit.Failed;
            }
            catch (Exception ex) when (ex.HResult == unchecked((int)0x80073D02)) { return SoftwareExit.InUse; }
        }
        if (InUse(entry.Name)) return SoftwareExit.InUse;
        var start = StartInfo(entry.Kind, file);
        if (!current()) return SoftwareExit.NoUser;
        using var process = Process.Start(start) ?? throw new InvalidOperationException("The installer did not start.");
        await process.WaitForExitAsync();
        return process.ExitCode switch
        {
            0 => SoftwareExit.Installed,
            1618 => SoftwareExit.InUse,
            _ => SoftwareExit.Failed
        };
    }

    internal static ProcessStartInfo StartInfo(string kind, string file)
    {
        var start = new ProcessStartInfo(file) { UseShellExecute = false, CreateNoWindow = true,
            WorkingDirectory = Path.GetDirectoryName(file)! };
        string[] options;
        switch (kind)
        {
            case "inno":
                options = ["/CURRENTUSER", "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART",
                    "/NOCLOSEAPPLICATIONS", "/NORESTARTAPPLICATIONS", "/SP-"];
                break;
            case "nsis":
                options = ["/S"];
                break;
            case "msi":
                const string policy = @"\Software\Policies\Microsoft\Windows\Installer";
                if (Registry.GetValue("HKEY_LOCAL_MACHINE" + policy, "AlwaysInstallElevated", 0) is 1 ||
                    Registry.GetValue("HKEY_CURRENT_USER" + policy, "AlwaysInstallElevated", 0) is 1)
                    throw new UnauthorizedAccessException("Elevated Windows Installer policy detected.");
                start.FileName = Path.Combine(Environment.SystemDirectory, "msiexec.exe");
                options = ["/i", file, "/qn", "/norestart", "ALLUSERS=2", "MSIINSTALLPERUSER=1", "REBOOT=ReallySuppress",
                    "MSIRESTARTMANAGERCONTROL=Disable", "MSIDISABLERMRESTART=1"];
                break;
            default: throw new InvalidDataException("Unsupported installer.");
        }
        foreach (string option in options) start.ArgumentList.Add(option);
        return start;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] private static extern nint LoadLibraryExW(string file, nint reserved, uint flags);
    [DllImport("kernel32.dll")] private static extern bool FreeLibrary(nint module);
    [DllImport("kernel32.dll", ExactSpelling = true)] private static extern nint FindResourceW(nint module, nint name, nint type);
    [DllImport("kernel32.dll")] private static extern nint LoadResource(nint module, nint resource);
    [DllImport("kernel32.dll")] private static extern uint SizeofResource(nint module, nint resource);
    [DllImport("kernel32.dll")] private static extern nint LockResource(nint resource);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] private static extern uint MsiOpenDatabaseW(string file, nint mode, out uint handle);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] private static extern uint MsiDatabaseOpenViewW(uint db, string query, out uint view);
    [DllImport("msi.dll")] private static extern uint MsiViewExecute(uint view, uint record);
    [DllImport("msi.dll")] private static extern uint MsiViewFetch(uint view, out uint record);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] private static extern uint MsiRecordGetStringW(uint record, uint field, StringBuilder value, ref uint length);
    [DllImport("msi.dll")] private static extern uint MsiCloseHandle(uint handle);
}
#endif
