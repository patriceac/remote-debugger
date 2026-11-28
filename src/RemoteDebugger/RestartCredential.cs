using System.Security.Cryptography;
using System.Text;
using RemoteDebugger.Core;
using Windows.Security.Credentials.UI;

namespace RemoteDebugger;

// Only the controller's interactive restart flow can release this credential.
internal sealed class RestartCredential
{
    private readonly string path;
    private readonly byte[] binding;
    internal RestartCredential(string root, string fingerprint, string accountSid)
    {
        if (!PairingExchange.ValidHash(fingerprint) || !(new System.Security.Principal.SecurityIdentifier(accountSid).IsAccountSid() || accountSid.StartsWith("S-1-12-1-", StringComparison.Ordinal)))
            throw new ArgumentException("A verified computer and Windows account are required.");
        binding = Convert.FromHexString(Safety.Hash("RemoteDebugger/Restart/v1/" + fingerprint.ToUpperInvariant() + "/" + accountSid));
        path = Path.Combine(root, "restart-credentials", Convert.ToHexString(binding) + ".dpapi");
    }

    internal bool Exists => File.Exists(path);
    internal bool SavedPin
    {
        get { using var file = File.OpenRead(path); return file.ReadByte() switch { 0 => false, 1 => true, _ => throw new InvalidDataException("Invalid sign-in method.") }; }
    }
    internal void Forget() => File.Delete(path);
    internal void Save(string secret, bool pin)
    {
        if (secret.Length is 0 or > 512 || secret.Any(char.IsControl)) throw new ArgumentException("Invalid Windows sign-in value.");
        byte[] plain = new byte[1 + Encoding.UTF8.GetByteCount(secret)];
        plain[0] = pin ? (byte)1 : (byte)0;
        Encoding.UTF8.GetBytes(secret, plain.AsSpan(1));
        string temp = path + "." + Guid.NewGuid().ToString("N");
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        try
        {
            using (var output = new FileStream(temp, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            {
                output.WriteByte(plain[0]);
                output.Write(ProtectedData.Protect(plain, binding, DataProtectionScope.CurrentUser));
            }
            File.Move(temp, path, true);
        }
        finally { CryptographicOperations.ZeroMemory(plain); File.Delete(temp); }
    }

    internal static async Task<bool> VerificationAvailableAsync()
    {
        return OperatingSystem.IsWindowsVersionAtLeast(10, 0, 17763) &&
            await UserConsentVerifier.CheckAvailabilityAsync() == UserConsentVerifierAvailability.Available;
    }

    internal async Task<bool> UseAfterVerificationAsync(IntPtr owner, string prompt,
        Func<ReadOnlyMemory<byte>, bool, Task> use, CancellationToken ct)
    {
        if (owner == IntPtr.Zero || !OperatingSystem.IsWindowsVersionAtLeast(10, 0, 17763)) return false;
        ct.ThrowIfCancellationRequested();
        var verification = await UserConsentVerifierInterop.RequestVerificationForWindowAsync(owner, prompt).AsTask(ct);
        if (verification != UserConsentVerificationResult.Verified) return false;
        ct.ThrowIfCancellationRequested();
        byte[] record = File.ReadAllBytes(path);
        if (record.Length < 2) throw new InvalidDataException("Incomplete stored sign-in method.");
        byte[] plain = ProtectedData.Unprotect(record[1..], binding, DataProtectionScope.CurrentUser);
        try
        {
            if (plain.Length < 2 || plain[0] > 1 || plain[0] != record[0]) throw new InvalidDataException("Invalid stored sign-in method.");
            await use(plain.AsMemory(1), plain[0] == 1);
            return true;
        }
        finally { CryptographicOperations.ZeroMemory(plain); }
    }
}
