using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;

namespace RemoteDebugger.Core;

public sealed record MobileEnrollmentRequest(string PublicKey, string EncryptionKey);
public sealed record MobileComputer(string Name, string Fingerprint, string Host, int Port, string Invitation,
    string WanHost, int WanPort, MobileWakeSettings? Wake);
public sealed record MobileWakeSettings(string MacAddress, string Destination, int Port);
public sealed record MobileEnrollmentEnvelope(string Format, string EphemeralKey, string Nonce, string Ciphertext, string Signature)
{
    public byte[] SignedMessage() => Encoding.UTF8.GetBytes($"{Format}|{EphemeralKey}|{Nonce}|{Ciphertext}");
}

public static class MobileEnrollment
{
    public const string Format = "RemoteDebugger.MobileEnrollment.v1";
    public const int MaximumBytes = 8192;

#if !RD_NATIVE_DESKTOP
    public static MobileEnrollmentEnvelope Create(MobileEnrollmentRequest phone, ECDsa authority,
        object? internetSettings, string relayBinding, DateTimeOffset now, IReadOnlyList<MobileComputer>? computers = null,
        bool receiveOnly = true)
    {
        if (phone.PublicKey == phone.EncryptionKey) throw new CryptographicException("Phone keys must have separate purposes.");
        using var receiver = ECDiffieHellman.Create();
        MobileController.ReadKey(receiver, phone.EncryptionKey);
        object access = receiveOnly
            ? ReceiverAccess(phone, internetSettings, relayBinding, now)
            : ControllerAccess(phone, authority, internetSettings, relayBinding, now, computers);
        byte[] data = JsonSerializer.SerializeToUtf8Bytes(access, Json.Options);
        using var ephemeral = ECDiffieHellman.Create(ECCurve.NamedCurves.nistP256);
        byte[] context = Context(phone);
        byte[] key = ephemeral.DeriveKeyFromHash(receiver.PublicKey, HashAlgorithmName.SHA256, null, context);
        byte[] nonce = RandomNumberGenerator.GetBytes(12);
        byte[] encrypted = new byte[data.Length + 16];
        try
        {
            using var aes = new AesGcm(key, 16);
            aes.Encrypt(nonce, data, encrypted.AsSpan(0, data.Length), encrypted.AsSpan(data.Length), context);
            var envelope = new MobileEnrollmentEnvelope(Format, Convert.ToBase64String(ephemeral.ExportSubjectPublicKeyInfo()),
                Convert.ToBase64String(nonce), Convert.ToBase64String(encrypted), "");
            return envelope with { Signature = Convert.ToBase64String(authority.SignData(envelope.SignedMessage(), HashAlgorithmName.SHA256)) };
        }
        finally
        {
            CryptographicOperations.ZeroMemory(key);
            CryptographicOperations.ZeroMemory(data);
        }
    }

    private static object ReceiverAccess(MobileEnrollmentRequest phone, object? internet, string relayBinding, DateTimeOffset now)
    {
        using var key = ECDsa.Create();
        MobileController.ReadKey(key, phone.PublicKey);
        if (internet == null || !PairingExchange.ValidHash(relayBinding))
            throw new InvalidOperationException("Receiving support on Android requires private relay access.");
        return new { role = "receiver", expiresUnix = now.Add(MobileController.Lifetime).ToUnixTimeSeconds(), relayBinding, internet };
    }

    private static object ControllerAccess(MobileEnrollmentRequest phone, ECDsa authority, object? internet,
        string relayBinding, DateTimeOffset now, IReadOnlyList<MobileComputer>? computers)
    {
        var credential = MobileController.Issue(authority, phone.PublicKey, relayBinding, now);
        var signingKey = PublicKey.CreateFromSubjectPublicKeyInfo(Convert.FromBase64String(phone.PublicKey), out _);
        var request = new CertificateRequest(new X500DistinguishedName("CN=RemoteDebugger Mobile Controller"), signingKey, HashAlgorithmName.SHA256);
        request.CertificateExtensions.Add(new X509BasicConstraintsExtension(false, false, 0, true));
        request.CertificateExtensions.Add(new X509KeyUsageExtension(X509KeyUsageFlags.DigitalSignature, true));
        request.CertificateExtensions.Add(new X509EnhancedKeyUsageExtension(new OidCollection { new("1.3.6.1.5.5.7.3.2") }, true));
        request.CertificateExtensions.Add(credential.ToExtension());
        using var certificate = request.Create(new X500DistinguishedName("CN=RemoteDebugger Controller"),
            X509SignatureGenerator.CreateForECDsa(authority), now.AddMinutes(-5),
            DateTimeOffset.FromUnixTimeSeconds(credential.ExpiresUnix), RandomNumberGenerator.GetBytes(16));
        return new { role = "controller", credential, certificate = Convert.ToBase64String(certificate.RawData), internet, computers };
    }

    public static byte[] Context(MobileEnrollmentRequest phone) =>
        Encoding.UTF8.GetBytes($"{Format}|{phone.PublicKey}|{phone.EncryptionKey}");
#endif
}
