using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Core.Tests;

public sealed class MobileControllerTests
{
    [Fact]
    public void EnrollmentIsEncryptedToThePhoneAndBindsItsSigningKey()
    {
        using var authority = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        using var phone = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        using var receiver = ECDiffieHellman.Create(ECCurve.NamedCurves.nistP256);
        var now = DateTimeOffset.UtcNow;
        var publicKey = Convert.ToBase64String(phone.ExportSubjectPublicKeyInfo());
        var request = new MobileEnrollmentRequest(publicKey, Convert.ToBase64String(receiver.ExportSubjectPublicKeyInfo()));
        var pc = new MobileComputer("Fixture-PC", Safety.Hash("computer"), "192.0.2.12", 45832, "1234567890ABCDEF",
            "fixture.example", 45833, new MobileWakeSettings("001122334455", "", 9));
        var issued = MobileEnrollment.Create(request, authority, new { privateSetup = "fixture" }, Safety.Hash("scope"), now, [pc]);
        Assert.DoesNotContain("fixture", Json.Text(issued));
        Assert.DoesNotContain(pc.Name, Json.Text(issued));
        Assert.True(authority.VerifyData(issued.SignedMessage(), Convert.FromBase64String(issued.Signature), HashAlgorithmName.SHA256));
        Assert.False(authority.VerifyData((issued with { Ciphertext = "modified" }).SignedMessage(), Convert.FromBase64String(issued.Signature), HashAlgorithmName.SHA256));

        var data = OpenEnrollment(issued, request, receiver);
        using var cert = new X509Certificate2(Convert.FromBase64String(data.Str("certificate")));
        string trusted = Convert.ToBase64String(authority.ExportSubjectPublicKeyInfo());
        string pin = Convert.ToHexString(SHA256.HashData(phone.ExportSubjectPublicKeyInfo()));
        Assert.Equal(publicKey, MobileController.FromCertificate(cert, now, trusted, pin)?.PublicKey);
        Assert.Null(MobileController.FromCertificate(cert, now, trusted, ""));
        Assert.Null(MobileController.FromCertificate(cert, now, trusted, Safety.Hash("another phone")));
        Assert.Null(MobileController.FromCertificate(cert, now.AddDays(91), trusted, pin));
        Assert.Null(MobileController.FromCertificate(cert, now, approvedKeySha256: pin));
        Assert.Equal("fixture", data.GetProperty("internet").Str("privateSetup"));
        Assert.Equal(pc, data.GetProperty("computers")[0].Deserialize<MobileComputer>(Json.Options));

        var changed = new CertificateRequest("CN=Another phone", authority, HashAlgorithmName.SHA256);
        changed.CertificateExtensions.Add(cert.Extensions[MobileController.CertificateExtension]!);
        using var substituted = changed.CreateSelfSigned(now.AddMinutes(-1), now.AddDays(1));
        Assert.Null(MobileController.FromCertificate(substituted, now, trusted, pin));

        var legacy = data.GetProperty("credential").Deserialize<MobileController>(Json.Options)!;
        var oldMessage = Encoding.UTF8.GetBytes($"RemoteDebugger.MobileController.v1|{legacy.PublicKey}|{legacy.ExpiresUnix}|{legacy.RelayBinding}");
        legacy = legacy with { Signature = Convert.ToBase64String(authority.SignData(oldMessage, HashAlgorithmName.SHA256)) };
        var oldRequest = new CertificateRequest(new X500DistinguishedName("CN=Legacy phone"), cert.PublicKey, HashAlgorithmName.SHA256);
        oldRequest.CertificateExtensions.Add(legacy.ToExtension());
        using var oldCertificate = oldRequest.Create(new X500DistinguishedName("CN=Fixture controller"),
            X509SignatureGenerator.CreateForECDsa(authority), now.AddMinutes(-1), now.AddDays(1), [1]);
        Assert.Null(MobileController.FromCertificate(oldCertificate, now, trusted, pin));
    }

    [Fact]
    public void ReceiverEnrollmentCarriesRelayAccessWithoutControllerCredentials()
    {
        using var authority = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        using var signing = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        using var receiver = ECDiffieHellman.Create(ECCurve.NamedCurves.nistP256);
        var request = new MobileEnrollmentRequest(Convert.ToBase64String(signing.ExportSubjectPublicKeyInfo()),
            Convert.ToBase64String(receiver.ExportSubjectPublicKeyInfo()));
        string binding = Safety.Hash("private relay");
        var issued = MobileEnrollment.Create(request, authority, new { privateSetup = "fixture" }, binding,
            DateTimeOffset.UtcNow, receiveOnly: true);
        var data = OpenEnrollment(issued, request, receiver);
        Assert.Equal("receiver", data.Str("role"));
        Assert.Equal(binding, data.Str("relayBinding"));
        Assert.Equal("fixture", data.GetProperty("internet").Str("privateSetup"));
        Assert.False(data.TryGetProperty("credential", out _));
        Assert.False(data.TryGetProperty("certificate", out _));
        Assert.False(data.TryGetProperty("computers", out _));
    }

    private static JsonElement OpenEnrollment(MobileEnrollmentEnvelope issued, MobileEnrollmentRequest request, ECDiffieHellman receiver)
    {
        using var ephemeral = ECDiffieHellman.Create();
        ephemeral.ImportSubjectPublicKeyInfo(Convert.FromBase64String(issued.EphemeralKey), out _);
        byte[] context = MobileEnrollment.Context(request);
        byte[] key = receiver.DeriveKeyFromHash(ephemeral.PublicKey, HashAlgorithmName.SHA256, null, context);
        byte[] ciphertext = Convert.FromBase64String(issued.Ciphertext);
        var plaintext = new byte[ciphertext.Length - 16];
        using var aes = new AesGcm(key, 16);
        aes.Decrypt(Convert.FromBase64String(issued.Nonce), ciphertext.AsSpan(0, plaintext.Length), ciphertext.AsSpan(plaintext.Length), plaintext, context);
        return JsonSerializer.Deserialize<JsonElement>(plaintext);
    }

    [Theory]
    [InlineData("update.begin")]
    [InlineData("admin.connect")]
    [InlineData("security.stage")]
    [InlineData("maintenance.session")]
    [InlineData("command")]
    public void PhoneAuthorityCannotPerformWindowsAdministration(string operation) =>
        Assert.False(MobileController.Allows(operation));

    [Fact]
    public void PhoneCanTransferFoldersWithoutControllingExplorer()
    {
        Assert.True(MobileController.Allows("files.manifest"));
        Assert.True(MobileController.Allows("files.createDirectories"));
        Assert.False(MobileController.Allows("shell.selection"));
        Assert.False(MobileController.Allows("shell.dropTarget"));
    }

    [Fact]
    public void PhoneSupportBecomesReadyWithoutClaimingBinaryMatch()
    {
        var session = new SupportSession();
        session.Pair(false, mobileController: true);
        Assert.True(session.Snapshot.Ready);
        Assert.False(session.Snapshot.BinaryMatched);
        Assert.Equal("connected", session.Snapshot.State);
        session.ResetForPairing();
        session.Pair(false);
        Assert.False(session.Snapshot.Ready);
        Assert.Equal("synchronizing", session.Snapshot.State);
    }
}
