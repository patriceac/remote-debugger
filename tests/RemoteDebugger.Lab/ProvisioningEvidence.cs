using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.NetworkInformation;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.ServiceProcess;
using System.Text.Json;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;

namespace RemoteDebugger.Lab;

/// <summary>
/// Binds generic GuestSetupV1 evidence to this product's fixture, then independently
/// checks the installed receipt, bytes, publisher and service configuration.
/// Product-specific provisioning policy belongs here, not in the shared harness.
/// </summary>
internal static partial class ProvisioningEvidence
{
    private const uint TokenQuery = 0x0008;
    private const int ErrorInsufficientBuffer = 122;
    private const int TokenElevationTypeInformation = 18;
    private const int TokenIntegrityLevelInformation = 25;
    private const int SecurityMandatoryMediumRid = 0x2000;
    private const int SecurityMandatoryHighRid = 0x3000;
    private const int SecurityMandatorySystemRid = 0x4000;
    private const int SecurityMandatoryLowRid = 0x1000;

    internal sealed record BrokerReceipt(
        int FormatVersion,
        string Contract,
        string RequestId,
        string FixtureSha256,
        string ManagedExecutablePath,
        string ManagedExecutableSha256,
        string ServiceExecutablePath,
        string ServiceExecutableSha256,
        string ServiceName,
        string ServiceStatus,
        string ServiceStartMode,
        string PublisherThumbprint,
        string RegisteredUserSid,
        string ReceiptPath,
        DateTimeOffset ProvisionedUtc,
        string EvidencePath);

    internal sealed record ProductIdentity(
        int ProcessId,
        long StartTicks,
        string ExecutablePath,
        string UserSid,
        int SessionId,
        string IntegrityLevel,
        string ElevationType,
        bool MediumIntegrity,
        bool NonFullElevation,
        bool InteractiveSession,
        bool RegisteredUserMatches,
        bool PathMatches)
    {
        public bool Accepted => MediumIntegrity && NonFullElevation && InteractiveSession && RegisteredUserMatches && PathMatches;
    }

    public static bool TryValidate(string expectedFixturePath, string output, out BrokerReceipt receipt, out string error, bool allowPowerSetup = false,
        bool legacyDemandStart = false, string? upgradedFixturePath = null)
    {
        receipt = null!;
        error = "";
        try
        {
            string evidencePath = SourceEvidencePath(output);
            if (!File.Exists(evidencePath))
            {
                error = "The SYSTEM broker did not publish the GuestSetupV1 evidence file.";
                return false;
            }
            var evidenceInfo = new FileInfo(evidencePath);
            if (evidenceInfo.Length <= 0 || evidenceInfo.Length > 128 * 1024)
                throw new InvalidDataException("The provisioning evidence file is outside the bounded size limit.");

            string expectedFixture = RequireRegularFile(expectedFixturePath, "expected fixture");
            string fixtureHash = HashFile(expectedFixture);
            string installedFixture = upgradedFixturePath == null ? expectedFixture : RequireRegularFile(upgradedFixturePath, "upgraded fixture");
            string installedHash = HashFile(installedFixture);
            string expectedStartMode = legacyDemandStart ? "demand" : "auto";
            string payloadRoot = Path.GetFullPath(Path.Combine(AppContext.BaseDirectory, ".."));
            string fixtureRelativePath = Path.GetRelativePath(payloadRoot, expectedFixture);
            string requestId = Path.GetFileName(Path.TrimEndingDirectorySeparator(Path.GetFullPath(output)));
            JsonElement value = JsonSerializer.Deserialize<JsonElement>(File.ReadAllText(evidencePath));
            string setupHash = fixtureHash;
            SetupReceipt setup;
            if (allowPowerSetup && string.Equals(RequiredString(value, "ExecutableRelativePath").Replace('/', '\\'), @"lab\RemoteDebugger.Lab.exe", StringComparison.OrdinalIgnoreCase))
            {
                string labPath = RequireRegularFile(Path.Combine(payloadRoot, "lab", "RemoteDebugger.Lab.exe"), "power setup Lab");
                setupHash = HashFile(labPath);
                if (!string.Equals(setupHash, HashFile(Environment.ProcessPath!), StringComparison.OrdinalIgnoreCase))
                    throw new InvalidDataException("The power setup Lab differs from the running test driver.");
                setup = ValidatePowerSetupReceipt(value, requestId, setupHash, expectedFixture, labPath, fixtureHash);
            }
            else setup = ValidateSetupReceipt(value, requestId, fixtureRelativePath, fixtureHash);
            string registeredSid = setup.UserSid;
            if (!string.Equals(registeredSid, WindowsIdentity.GetCurrent().User?.Value, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The setup account does not match the interactive Lab user.");

            string stagedPath = RequireProtectedFile(setup.StagedExecutablePath, SetupRoot(requestId), "staged setup executable");
            if (!string.Equals(HashFile(stagedPath), setupHash, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The staged setup executable bytes do not match the requested fixture.");
            string managedPath = RequireProtectedFile(SupportPlatformPaths.ApplicationExecutable, SupportPlatformPaths.ProductDirectory, "managed application");
            string servicePath = RequireProtectedFile(SupportPlatformPaths.ServiceExecutable, SupportPlatformPaths.InstallDirectory, "support service");
            string managedHash = HashFile(managedPath);
            string serviceHash = HashFile(servicePath);
            if (!string.Equals(managedHash, installedHash, StringComparison.OrdinalIgnoreCase) || !string.Equals(serviceHash, installedHash, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The managed application and support service must both match the requested fixture bytes.");

            string publisher = AuthenticodeVerifier.InspectForEnrollment(installedFixture).SignerThumbprint;
            string receiptPath = RequireProtectedFile(SupportPlatformPaths.ProvisioningReceiptPath, SupportPlatformPaths.StateDirectory, "product provisioning receipt");
            DateTimeOffset provisionedUtc = ValidateProductReceipt(receiptPath, managedPath, servicePath, publisher, registeredSid, expectedStartMode);
            using var service = new ServiceController(SupportPlatformPaths.ServiceName);
            using var serviceKey = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + SupportPlatformPaths.ServiceName);
            if (service.StartType != (legacyDemandStart ? ServiceStartMode.Manual : ServiceStartMode.Automatic)
                || !string.Equals(serviceKey?.GetValue("ObjectName") as string, "LocalSystem", StringComparison.OrdinalIgnoreCase)
                || !string.Equals(serviceKey?.GetValue("ImagePath") as string, $"\"{servicePath}\" --platform-service", StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The installed support service does not match the requested LocalSystem start mode: " + expectedStartMode);

            string collectedEvidencePath = EvidencePath(output);
            File.Copy(evidencePath, collectedEvidencePath, true);
            receipt = new BrokerReceipt(ExpectedFormatVersion, ContractName, requestId, fixtureHash, managedPath, managedHash, servicePath, serviceHash,
                SupportPlatformPaths.ServiceName, service.Status.ToString(), expectedStartMode, publisher, registeredSid, receiptPath, provisionedUtc, collectedEvidencePath);
            return true;
        }
        catch (Exception ex)
        {
            error = ex.Message;
            receipt = null!;
            return false;
        }
    }

    public static ProductIdentity InspectProduct(Process process, string expectedPath, string registeredSid)
    {
        process.Refresh();
        using var processHandle = OpenProcess(0x1000, false, process.Id); // PROCESS_QUERY_LIMITED_INFORMATION also permits elevated targets.
        if (processHandle.IsInvalid) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        var imagePath = new System.Text.StringBuilder(32768);
        int imagePathLength = imagePath.Capacity;
        if (!QueryFullProcessImageName(processHandle, 0, imagePath, ref imagePathLength)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        string executablePath = Path.GetFullPath(imagePath.ToString());
        if (!OpenProcessToken(processHandle.DangerousGetHandle(), TokenQuery, out var token)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        using (token)
        using (var identity = new WindowsIdentity(token.DangerousGetHandle()))
        {
            string sid = identity.User?.Value ?? "";
            string integrity = ReadIntegrityLevel(token);
            string elevation = ReadElevationType(token);
            int sessionId = process.SessionId;
            string currentSid = WindowsIdentity.GetCurrent().User?.Value ?? "";
            bool medium = string.Equals(integrity, "Medium", StringComparison.Ordinal);
            bool nonFull = !string.Equals(elevation, "Full", StringComparison.Ordinal);
            return new ProductIdentity(process.Id, process.StartTime.ToUniversalTime().Ticks, executablePath, sid, sessionId, integrity, elevation, medium, nonFull, sessionId > 0, string.Equals(sid, registeredSid, StringComparison.OrdinalIgnoreCase), PathsEqual(executablePath, expectedPath));
        }
    }

    public static string[] LocalIPv4Addresses()
    {
        var addresses = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var adapter in NetworkInterface.GetAllNetworkInterfaces().Where(x => x.OperationalStatus == OperationalStatus.Up))
        foreach (var address in adapter.GetIPProperties().UnicastAddresses.Where(x => x.Address.AddressFamily == System.Net.Sockets.AddressFamily.InterNetwork))
            addresses.Add(address.Address.ToString());
        return addresses.OrderBy(x => x, StringComparer.Ordinal).ToArray();
    }

    public static bool IsRemoteCoordinationAddress(string host, IEnumerable<string> localAddresses, out string normalizedHost)
    {
        normalizedHost = "";
        if (!IPAddress.TryParse(host, out var address)) return false;
        address = NormalizeAddress(address);
        if (IPAddress.IsLoopback(address) || address.Equals(IPAddress.Any) || address.Equals(IPAddress.IPv6Any)) return false;
        normalizedHost = address.ToString();
        foreach (string localText in localAddresses)
            if (IPAddress.TryParse(localText, out var local) && NormalizeAddress(local).Equals(address)) return false;
        return true;
    }

    public static bool HasLocalSystemService(IEnumerable<string> rows, string expectedServicePath)
    {
        foreach (string row in rows)
        {
            string[] fields = row.Split('|');
            if (fields.Length < 5) continue;
            if (!fields[0].Contains("RemoteDebugger", StringComparison.OrdinalIgnoreCase)
                || !fields[1].Equals("Running", StringComparison.OrdinalIgnoreCase)
                || !fields[3].Equals("LocalSystem", StringComparison.OrdinalIgnoreCase)) continue;
            if (fields[4].Contains(expectedServicePath, StringComparison.OrdinalIgnoreCase)) return true;
        }
        return false;
    }

    public static string[] ReadSupportService()
    {
        using var service = new ServiceController(SupportPlatformPaths.ServiceName);
        using var key = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + SupportPlatformPaths.ServiceName);
        return [$"{service.ServiceName}|{service.Status}|{service.StartType}|{key?.GetValue("ObjectName")}|{key?.GetValue("ImagePath")}"];
    }

    private static DateTimeOffset ValidateProductReceipt(string path, string managedPath, string servicePath, string publisher, string registeredSid, string expectedStartMode)
    {
        JsonElement value = JsonSerializer.Deserialize<JsonElement>(File.ReadAllText(path));
        if (!TryGetBoolean(value, "Provisioned", out bool provisioned) || !provisioned) throw new InvalidDataException("The product provisioning receipt is not marked Provisioned.");
        if (!PathsEqual(RequiredString(value, "ManagedApplicationPath"), managedPath)) throw new InvalidDataException("The product receipt names a different managed application.");
        if (!PathsEqual(RequiredString(value, "ServiceExecutablePath"), servicePath)) throw new InvalidDataException("The product receipt names a different support service.");
        if (!string.Equals(RequiredString(value, "PublisherThumbprint"), publisher, StringComparison.OrdinalIgnoreCase)) throw new InvalidDataException("The product receipt publisher does not match the signed fixture.");
        if (!string.Equals(RequiredString(value, "RegisteredUserSid"), registeredSid, StringComparison.OrdinalIgnoreCase)) throw new InvalidDataException("The product receipt interactive SID does not match the setup account.");
        if (!string.Equals(RequiredString(value, "ServiceStartMode"), expectedStartMode, StringComparison.OrdinalIgnoreCase)) throw new InvalidDataException("The product receipt has the wrong service start mode.");
        if (!DateTimeOffset.TryParse(RequiredString(value, "ProvisionedUtc"), out var provisionedUtc)) throw new InvalidDataException("The product receipt has no valid provisioning timestamp.");
        return provisionedUtc;
    }

    private static string RequireRegularFile(string path, string description)
    {
        if (string.IsNullOrWhiteSpace(path)) throw new InvalidDataException($"The {description} path is empty.");
        string full = Path.GetFullPath(path);
        if (!File.Exists(full)) throw new FileNotFoundException($"The {description} does not exist.", full);
        if ((File.GetAttributes(full) & FileAttributes.ReparsePoint) != 0) throw new InvalidDataException($"The {description} is a reparse point.");
        return full;
    }

    private static string RequireProtectedFile(string path, string root, string description)
    {
        string full = RequireRegularFile(path, description);
        string rootFull = Path.GetFullPath(root).TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
        string prefix = rootFull + Path.DirectorySeparatorChar;
        if (!full.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)) throw new InvalidDataException($"The {description} is outside the protected installation root.");
        for (string? cursor = full; cursor != null && cursor.Length >= rootFull.Length; cursor = Path.GetDirectoryName(cursor))
        {
            if ((File.Exists(cursor) || Directory.Exists(cursor)) && (File.GetAttributes(cursor) & FileAttributes.ReparsePoint) != 0)
                throw new InvalidDataException($"The {description} path contains a reparse point.");
            if (PathsEqual(cursor, rootFull)) break;
        }
        return full;
    }

    private static string HashFile(string path)
    {
        using var stream = File.Open(path, FileMode.Open, FileAccess.Read, FileShare.Read);
        return Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(stream));
    }

    private static IPAddress NormalizeAddress(IPAddress address) => address.IsIPv4MappedToIPv6 ? address.MapToIPv4() : address;

    private static string ReadElevationType(SafeFileHandle token)
    {
        int value = ReadTokenInt(token, TokenElevationTypeInformation);
        return value switch { 1 => "Default", 2 => "Full", 3 => "Limited", _ => "Unknown" };
    }

    private static string ReadIntegrityLevel(SafeFileHandle token)
    {
        int length = 0;
        _ = GetTokenInformation(token, TokenIntegrityLevelInformation, IntPtr.Zero, 0, out length);
        if (Marshal.GetLastWin32Error() != ErrorInsufficientBuffer || length <= 0) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        IntPtr buffer = Marshal.AllocHGlobal(length);
        try
        {
            if (!GetTokenInformation(token, TokenIntegrityLevelInformation, buffer, length, out _)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            IntPtr sid = Marshal.ReadIntPtr(buffer);
            string value = new SecurityIdentifier(sid).Value;
            int rid = int.Parse(value.Split('-').Last(), System.Globalization.CultureInfo.InvariantCulture);
            return rid switch { >= SecurityMandatorySystemRid => "System", >= SecurityMandatoryHighRid => "High", >= SecurityMandatoryMediumRid => "Medium", >= SecurityMandatoryLowRid => "Low", _ => "Untrusted" };
        }
        finally { Marshal.FreeHGlobal(buffer); }
    }

    private static int ReadTokenInt(SafeFileHandle token, int informationClass)
    {
        int length = sizeof(int);
        IntPtr buffer = Marshal.AllocHGlobal(length);
        try
        {
            if (!GetTokenInformation(token, informationClass, buffer, length, out _)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            return Marshal.ReadInt32(buffer);
        }
        finally { Marshal.FreeHGlobal(buffer); }
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern SafeFileHandle OpenProcess(uint desiredAccess, bool inheritHandle, int processId);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool QueryFullProcessImageName(SafeFileHandle process, uint flags, System.Text.StringBuilder imagePath, ref int size);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool OpenProcessToken(IntPtr processHandle, uint desiredAccess, out SafeFileHandle tokenHandle);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetTokenInformation(SafeFileHandle tokenHandle, int tokenInformationClass, IntPtr tokenInformation, int tokenInformationLength, out int returnLength);
}
