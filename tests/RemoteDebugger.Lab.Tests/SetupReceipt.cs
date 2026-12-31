// GuestSetupV1 is an external QA contract. Validate a recorded receipt without
// loading the product, inspecting a process or contacting the Windows service.
using System.Security.Principal;
using System.Text.Json;

namespace RemoteDebugger.Lab;

internal static partial class ProvisioningEvidence
{
    public const string EvidenceFileName = "lab-guest-setup.json";
    public const string ContractName = "GuestSetupV1";
    private const int ExpectedFormatVersion = 1;
    internal sealed record SetupReceipt(string UserSid, string StagedExecutablePath, DateTimeOffset CompletedUtc);

    public static string EvidencePath(string output) => Path.Combine(output, EvidenceFileName);
    private static string SetupRoot(string requestId) => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData), "CodexHarness", "GuestSetup", requestId);

    public static string SourceEvidencePath(string output)
    {
        string requestId = Path.GetFileName(Path.TrimEndingDirectorySeparator(Path.GetFullPath(output)));
        if (requestId.Length == 0 || requestId.Length > 128 || requestId.Any(c => !(char.IsLetterOrDigit(c) || c is '.' or '_' or '-')))
            throw new InvalidDataException("The Lab output directory does not identify a valid broker request.");
        return Path.Combine(SetupRoot(requestId), "guest-setup.json");
    }

    internal static SetupReceipt ValidateSetupReceipt(JsonElement value, string requestId, string fixtureRelativePath, string fixtureHash)
        => ValidateSetupReceipt(value, requestId, fixtureRelativePath, fixtureHash, ["cli", "platform-provision"]);

    internal static SetupReceipt ValidatePowerSetupReceipt(JsonElement value, string requestId, string labHash, string fixturePath, string labPath, string fixtureHash)
        => ValidateSetupReceipt(value, requestId, @"lab\RemoteDebugger.Lab.exe", labHash, ["powersetup", fixturePath, labPath, fixtureHash]);

    private static SetupReceipt ValidateSetupReceipt(JsonElement value, string requestId, string fixtureRelativePath, string fixtureHash, string[] expectedArguments)
    {
        if (RequiredInt(value, "FormatVersion") != ExpectedFormatVersion || RequiredString(value, "Contract") != ContractName)
            throw new InvalidDataException("The setup evidence is not GuestSetupV1 format 1.");
        if (RequiredString(value, "RequestId") != requestId) throw new InvalidDataException("The setup evidence belongs to another request.");
        string relative = RequiredString(value, "ExecutableRelativePath").Replace('/', '\\');
        if (!string.Equals(relative, fixtureRelativePath.Replace('/', '\\'), StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("The setup executable path does not match the requested fixture.");
        foreach (string key in new[] { "ExecutableSha256", "StagedExecutableSha256" })
            if (!string.Equals(NormalizeHash(RequiredString(value, key), key), fixtureHash, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException($"{key} does not match the requested fixture.");
        if (!RequiredArray(value, "Arguments").EnumerateArray().Select(argument => argument.GetString()).SequenceEqual(expectedArguments))
            throw new InvalidDataException("The setup arguments do not match the supported provisioner.");
        if (!TryGetBoolean(value, "Succeeded", out bool succeeded) || !succeeded || RequiredInt(value, "ExitCode") != 0)
            throw new InvalidDataException("The setup process did not exit successfully.");
        JsonElement identity = RequiredObject(value, "Identity");
        if (!TryGetBoolean(identity, "IsAdministrator", out bool administrator) || !administrator)
            throw new InvalidDataException("The setup process did not run as administrator.");
        string sid = RequiredString(identity, "UserSid");
        _ = new SecurityIdentifier(sid);
        if (!DateTimeOffset.TryParse(RequiredString(value, "StartedUtc"), out var started)
            || !DateTimeOffset.TryParse(RequiredString(value, "CompletedUtc"), out var completed) || completed < started)
            throw new InvalidDataException("The setup evidence has invalid timestamps.");
        string stagedPath = RequiredString(value, "StagedExecutablePath");
        if (!PathsEqual(stagedPath, Path.Combine(SetupRoot(requestId), "stage", Path.GetFileName(relative))))
            throw new InvalidDataException("The setup executable is outside the request's protected staging path.");
        return new SetupReceipt(sid, stagedPath, completed);
    }

    private static string NormalizeHash(string value, string field)
    {
        string normalized = value.Trim();
        if (normalized.Length != 64 || normalized.Any(c => !Uri.IsHexDigit(c))) throw new InvalidDataException($"{field} must be a 64-character SHA-256 value.");
        return normalized.ToUpperInvariant();
    }

    private static string RequiredString(JsonElement value, string key)
    {
        if (TryGetString(value, key, out string result) && result.Length > 0) return result;
        throw new InvalidDataException($"Provisioning evidence is missing {key}.");
    }

    private static int RequiredInt(JsonElement value, string key)
    {
        if (TryGetProperty(value, key, out var result) && result.ValueKind == JsonValueKind.Number && result.TryGetInt32(out int number)) return number;
        throw new InvalidDataException($"Provisioning evidence is missing {key}.");
    }

    private static JsonElement RequiredObject(JsonElement value, string key)
    {
        if (TryGetProperty(value, key, out var result) && result.ValueKind == JsonValueKind.Object) return result;
        throw new InvalidDataException($"Setup evidence is missing {key}.");
    }

    private static JsonElement RequiredArray(JsonElement value, string key)
    {
        if (TryGetProperty(value, key, out var result) && result.ValueKind == JsonValueKind.Array) return result;
        throw new InvalidDataException($"Setup evidence is missing {key}.");
    }

    private static bool TryGetString(JsonElement value, string key, out string result)
    {
        result = "";
        if (!TryGetProperty(value, key, out var property) || property.ValueKind != JsonValueKind.String) return false;
        result = property.GetString() ?? "";
        return true;
    }

    private static bool TryGetBoolean(JsonElement value, string key, out bool result)
    {
        result = false;
        if (!TryGetProperty(value, key, out var property)) return false;
        if (property.ValueKind == JsonValueKind.True) { result = true; return true; }
        if (property.ValueKind == JsonValueKind.False) return true;
        return false;
    }

    private static bool TryGetProperty(JsonElement value, string key, out JsonElement result)
    {
        if (value.ValueKind == JsonValueKind.Object)
        {
            foreach (var property in value.EnumerateObject())
                if (string.Equals(property.Name, key, StringComparison.OrdinalIgnoreCase)) { result = property.Value; return true; }
        }
        result = default;
        return false;
    }

    private static bool PathsEqual(string left, string right) => string.Equals(Path.GetFullPath(left), Path.GetFullPath(right), StringComparison.OrdinalIgnoreCase);
}
