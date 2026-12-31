using System.Formats.Asn1;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;

namespace RemoteDebugger.Core;

/// <summary>Support-only authorization for a phone's non-exportable signing key.</summary>
public sealed record MobileController(string PublicKey, long ExpiresUnix, string RelayBinding, string Signature)
{
    public const string Format = "RemoteDebugger.MobileController.v2";
    public const string CertificateExtension = "1.3.6.1.4.1.57264.45832.1";
    public static readonly TimeSpan Lifetime = TimeSpan.FromDays(90);

#if RD_NATIVE_DESKTOP
    internal static T Query<T>(object command) =>
        JsonSerializer.Deserialize<T>(NativeSecurity.Invoke("rd_mobile_identity", 0, command), Json.Options)!;

    public static bool Allows(string operation) => Query<bool>(new { op = "allows", operation });
    public static string KeyHash(string publicKey) => Query<string>(new { op = "hash", key = publicKey });

    public ECDsa Verify(DateTimeOffset now, string authorityKey = UpdateAdminProof.TrustedPublicKey)
    {
        NativeSecurity.Invoke("rd_mobile_identity", 0,
            new { op = "verify", credential = this, authority = authorityKey, now = now.ToUnixTimeSeconds() });
        var key = ECDsa.Create();
        try { key.ImportSubjectPublicKeyInfo(Convert.FromBase64String(PublicKey), out _); return key; }
        catch { key.Dispose(); throw; }
    }
#else
    public static MobileController Issue(ECDsa authority, string publicKey, string relayBinding, DateTimeOffset now)
    {
        using var key = ECDsa.Create();
        ReadKey(key, publicKey);
        if (!PairingExchange.ValidHash(relayBinding))
            throw new ArgumentException("Invalid relay identity.");
        var credential = new MobileController(publicKey, now.Add(Lifetime).ToUnixTimeSeconds(), relayBinding, "");
        return credential with { Signature = Convert.ToBase64String(authority.SignData(credential.Message(), HashAlgorithmName.SHA256)) };
    }

    public bool IsCurrent(DateTimeOffset now) =>
        ExpiresUnix > now.ToUnixTimeSeconds() && ExpiresUnix <= now.Add(Lifetime).AddMinutes(5).ToUnixTimeSeconds();

    public static string KeyHash(string publicKey) =>
        Convert.ToHexString(SHA256.HashData(Convert.FromBase64String(publicKey)));

    public ECDsa Verify(DateTimeOffset now, string authorityKey = UpdateAdminProof.TrustedPublicKey)
    {
        if (!IsCurrent(now) || !PairingExchange.ValidHash(RelayBinding))
            throw new CryptographicException("Phone authorization is invalid or expired.");
        using var authority = ECDsa.Create();
        ReadKey(authority, authorityKey);
        if (Signature?.Length != 88 || !authority.VerifyData(Message(), Convert.FromBase64String(Signature), HashAlgorithmName.SHA256))
            throw new CryptographicException("Phone authorization is not signed by the controller.");
        var key = ECDsa.Create();
        try { ReadKey(key, PublicKey); return key; }
        catch { key.Dispose(); throw; }
    }

    public X509Extension ToExtension()
    {
        var writer = new AsnWriter(AsnEncodingRules.DER);
        writer.WriteOctetString(JsonSerializer.SerializeToUtf8Bytes(this, Json.Options));
        return new X509Extension(CertificateExtension, writer.Encode(), false);
    }
#endif

    public static MobileController? FromCertificate(X509Certificate? certificate, DateTimeOffset now,
        string relayBinding, string authorityKey = UpdateAdminProof.TrustedPublicKey)
    {
        if (certificate == null) return null;
        try
        {
            using var parsed = new X509Certificate2(certificate);
            var extension = parsed.Extensions[CertificateExtension];
            if (extension?.RawData is not { Length: > 0 and <= 1024 } encoded) return null;
#if !RD_NATIVE_DESKTOP
            if (parsed.NotBefore.ToUniversalTime() > now.UtcDateTime || parsed.NotAfter.ToUniversalTime() <= now.UtcDateTime) return null;
#endif
            var reader = new AsnReader(encoded, AsnEncodingRules.DER);
            var credential = JsonSerializer.Deserialize<MobileController>(reader.ReadOctetString(), Json.Options);
            reader.ThrowIfNotEmpty();
            using var leaf = parsed.GetECDsaPublicKey();
#if RD_NATIVE_DESKTOP
            if (credential == null || leaf == null) return null;
            NativeSecurity.Invoke("rd_mobile_identity", 0, new
            {
                op = "certificate", credential, authority = authorityKey, now = now.ToUnixTimeSeconds(),
                leaf = Convert.ToBase64String(leaf.ExportSubjectPublicKeyInfo()), group = relayBinding,
                from = new DateTimeOffset(parsed.NotBefore.ToUniversalTime()).ToUnixTimeSeconds(),
                until = new DateTimeOffset(parsed.NotAfter.ToUniversalTime()).ToUnixTimeSeconds()
            });
#else
            if (credential == null || leaf == null || credential.PublicKey != Convert.ToBase64String(leaf.ExportSubjectPublicKeyInfo()) ||
                credential.RelayBinding != relayBinding)
                return null;
            using var verified = credential.Verify(now, authorityKey);
#endif
            return credential;
        }
        catch (Exception ex) when (ex is CryptographicException or JsonException or FormatException or ArgumentException or AsnContentException)
        { return null; }
    }

#if !RD_NATIVE_DESKTOP
    public static bool Allows(string operation) => operation is
        "pair.v2" or "connection.candidates" or "session.heartbeat" or "session.disconnect" or "session.end" or
        "status" or "system" or "processes" or "process.info" or "network" or "services" or "events" or "history" or
        "monitors" or "screen.stream" or "screen.refresh" or "screen.lock" or "screenshot" or "ui.input.open" or "ui.input" or "ui.key" or
        "files" or "files.manifest" or "files.createDirectories" or
        "file.info" or "file.upload" or "file.download" or "upload.begin" or "upload.abort" or
        "clipboard.begin" or "clipboard.read" or "clipboard.write" or "wake.info" or "wake" or "cancel";

    internal static void ReadKey(ECAlgorithm algorithm, string encoded)
    {
        if (encoded?.Length != 124) throw new CryptographicException("Expected a P-256 public key.");
        byte[] key = Convert.FromBase64String(encoded);
        algorithm.ImportSubjectPublicKeyInfo(key, out int used);
        if (used != key.Length || algorithm.ExportParameters(false).Curve.Oid.Value != "1.2.840.10045.3.1.7" ||
            Convert.ToBase64String(algorithm.ExportSubjectPublicKeyInfo()) != encoded)
            throw new CryptographicException("Expected a canonical P-256 public key.");
    }

    private byte[] Message() => Encoding.UTF8.GetBytes(
        FormattableString.Invariant($"{Format}|{PublicKey}|{ExpiresUnix}|{RelayBinding}"));
#endif
}
