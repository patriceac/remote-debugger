using System.Security.Cryptography;
using System.Text;

namespace RemoteDebugger.Core;

public static class UpdateAdminProof
{
    public const string TrustedPublicKey = MaintenanceAuthority.PublicKey;

    public static string Sign(ECDsa key, string nonce, string target, string operation, string binary) =>
        Convert.ToBase64String(key.SignData(Message(nonce, target, operation, binary), HashAlgorithmName.SHA256));

    public static void Verify(string proof, string nonce, string target, string operation, string binary,
        string publicKey = TrustedPublicKey)
    {
        try
        {
            using var key = ECDsa.Create();
            key.ImportSubjectPublicKeyInfo(Convert.FromBase64String(publicKey), out _);
            if (proof.Length > 256 || !key.VerifyData(Message(nonce, target, operation, binary),
                Convert.FromBase64String(proof), HashAlgorithmName.SHA256))
                throw new CryptographicException();
        }
        catch (Exception ex) when (ex is CryptographicException or FormatException or ArgumentException)
        { throw new UnauthorizedAccessException("This device is not an authorized update administrator."); }
    }

    public static void VerifyMobile(string proof, string nonce, string target, string operation, string binary,
        MobileController delegation, DateTimeOffset now, string relayBinding)
    {
        if (operation is not ("support.discover" or "support.relay"))
            throw new UnauthorizedAccessException("Phone authorization permits discovery and support only.");
        if (delegation.RelayBinding != relayBinding)
            throw new UnauthorizedAccessException("This phone is not approved to control devices.");
        using var key = delegation.Verify(now);
        Verify(proof, nonce, target, operation, binary, Convert.ToBase64String(key.ExportSubjectPublicKeyInfo()));
    }

    public static bool IsAdminRequest(string operation) => operation is "admin.inspect" or "admin.connect" or "admin.wake" or "admin.checkNow";

    private static byte[] Message(string nonce, string target, string operation, string binary)
    {
        UpdatePolicy.ValidateSha256(nonce, "update challenge");
        UpdatePolicy.ValidateSha256(target, "target identity");
        UpdatePolicy.ValidateSha256(binary, "controller executable");
        if (!IsAdminRequest(operation) && operation is not ("update.begin" or "updater.checkNow" or "support.discover" or "support.relay" or "setup.network"))
            throw new ArgumentException("Invalid administrator operation.");
        return Encoding.UTF8.GetBytes($"RemoteDebugger.UpdateAdmin.v1|{nonce.ToUpperInvariant()}|{target.ToUpperInvariant()}|{operation}|{binary.ToUpperInvariant()}");
    }
}
