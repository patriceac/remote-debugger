using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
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

        using var ephemeral = ECDiffieHellman.Create();
        ephemeral.ImportSubjectPublicKeyInfo(Convert.FromBase64String(issued.EphemeralKey), out _);
        byte[] context = MobileEnrollment.Context(request);
        byte[] key = receiver.DeriveKeyFromHash(ephemeral.PublicKey, HashAlgorithmName.SHA256, null, context);
        byte[] ciphertext = Convert.FromBase64String(issued.Ciphertext);
        var plaintext = new byte[ciphertext.Length - 16];
        using var aes = new AesGcm(key, 16);
        aes.Decrypt(Convert.FromBase64String(issued.Nonce), ciphertext.AsSpan(0, plaintext.Length), ciphertext.AsSpan(plaintext.Length), plaintext, context);
        var data = JsonSerializer.Deserialize<JsonElement>(plaintext);
        using var cert = new X509Certificate2(Convert.FromBase64String(data.Str("certificate")));
        string trusted = Convert.ToBase64String(authority.ExportSubjectPublicKeyInfo());
        Assert.Equal(publicKey, MobileController.FromCertificate(cert, now, trusted)?.PublicKey);
        Assert.Null(MobileController.FromCertificate(cert, now.AddDays(91), trusted));
        Assert.Null(MobileController.FromCertificate(cert, now));
        Assert.Equal("fixture", data.GetProperty("internet").Str("privateSetup"));
        Assert.Equal(pc, data.GetProperty("computers")[0].Deserialize<MobileComputer>(Json.Options));

        var changed = new CertificateRequest("CN=Another phone", authority, HashAlgorithmName.SHA256);
        changed.CertificateExtensions.Add(cert.Extensions[MobileController.CertificateExtension]!);
        using var substituted = changed.CreateSelfSigned(now.AddMinutes(-1), now.AddDays(1));
        Assert.Null(MobileController.FromCertificate(substituted, now, trusted));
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
