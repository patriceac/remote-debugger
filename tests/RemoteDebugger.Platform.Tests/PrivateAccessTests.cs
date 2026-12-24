using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class PrivateAccessTests
{
    private static InternetSettings Profile() => new("https://relay.example",
        GroupId: new string('B', 64), SecurityId: Guid.NewGuid().ToString("N"));

    [Fact]
    public void UpdaterEnrollmentUsesOnlyTheEnabledMachinesExistingPrivateIdentity()
    {
        var root = Directory.CreateTempSubdirectory("rd-enrollment-").FullName;
        try
        {
            var profile = Profile() with { RelayUrl = WindowsFeed.Origin };
            profile.Save(root);
            Assert.Null(UpdaterEnrollment.EligibleIdentity(root, true));
            AgentServer.CreateIdentity(root);
            string device = AgentServer.StoredFingerprint(root)!;
            Assert.Equal(device, UpdaterEnrollment.EligibleIdentity(root, true));
            Assert.Null(UpdaterEnrollment.EligibleIdentity(root, false));
            PrivateAccess.MarkRemoved(root, profile, device);
            Assert.Null(UpdaterEnrollment.EligibleIdentity(root, true));
        }
        finally { Directory.Delete(root, true); }
    }

    [Fact]
    public async Task AccessProvesPossessionOfTheExistingTlsKeyAndBindsTheExactRequest()
    {
        var root = Directory.CreateTempSubdirectory("rd-proof-").FullName;
        try
        {
            AgentServer.CreateIdentity(root);
            string fingerprint = AgentServer.StoredFingerprint(root)!;
            using var request = PrivateAccess.Request(root, Profile(), fingerprint, null);
            Assert.Null(request.Headers.Authorization);
            Assert.True(request.Headers.CacheControl!.NoStore);
            string Header(string name) => request.Headers.GetValues("X-Device-" + name).Single();
            using var cert = new X509Certificate2(Convert.FromBase64String(Header("Certificate")));
            Assert.Equal(fingerprint, cert.GetCertHashString(HashAlgorithmName.SHA256));
            using var key = cert.GetRSAPublicKey()!;
            var body = await request.Content!.ReadAsByteArrayAsync();
            var message = string.Join("\n", "RD.Device.1", "POST", "/v1/access", Convert.ToHexString(SHA256.HashData(body)),
                Header("Time"), Header("Nonce"), "");
            var signature = Convert.FromBase64String(Header("Signature"));
            bool Verify(string text) => key.VerifyData(Encoding.UTF8.GetBytes(text), signature, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
            Assert.True(Verify(message));
            Assert.False(Verify(message.Replace("/v1/access", "/v1/grant")));
            Assert.Throws<ArgumentException>(() => PrivateAccess.Request(root, Profile(), "", null));
            using var phone = ECDsa.Create(ECCurve.NamedCurves.nistP256);
            var spki = phone.ExportSubjectPublicKeyInfo();
            using var mobile = PrivateAccess.Request(root, Profile(), fingerprint, Convert.ToBase64String(spki), Safety.Hash("phone"));
            using var access = JsonDocument.Parse(await mobile.Content!.ReadAsByteArrayAsync());
            Assert.Equal(Convert.ToHexString(SHA256.HashData(spki)), access.RootElement.Str("controllerKeySha256"));
        }
        finally { Directory.Delete(root, true); }
    }

    [Fact]
    public void SignedInstallerProfilePreservesIdentityWithoutGrantingAuthority()
    {
        var root = Directory.CreateTempSubdirectory("rd-network-").FullName;
        try
        {
            using var signer = ECDsa.Create(ECCurve.NamedCurves.nistP256);
            var admin = Convert.ToBase64String(signer.ExportSubjectPublicKeyInfo());
            var settings = Profile();
            var profile = new NetworkProfile(NetworkProfile.Kind, settings.RelayUrl, settings.SecurityId,
                settings.GroupId, UpdateAdminProof.Sign(signer, Safety.Hash(settings.SecurityId), settings.GroupId,
                "setup.network", Safety.Hash(settings.RelayUrl)));
            Assert.Throws<UnauthorizedAccessException>(() => (profile with { RelayUrl = "https://other.example" }).Import(root, admin));
            profile.ValidateUpgrade(root, admin);
            Assert.Null(AgentServer.StoredFingerprint(root));
            Assert.Null(InternetSettings.Load(root));
            profile.Import(root, admin);
            var original = AgentServer.StoredFingerprint(root);
            Assert.NotNull(original);
            profile.ValidateUpgrade(root, admin);
            profile.Import(root, admin);
            Assert.Equal(original, AgentServer.StoredFingerprint(root));
            Assert.Equal(settings, InternetSettings.Load(root));
            Assert.False(new UpdateAdminStore(root).CanControl);
            File.Delete(Path.Combine(root, "identity.pfx.dpapi"));
            Assert.Throws<CryptographicException>(() => profile.ValidateUpgrade(root, admin));
            Assert.Null(AgentServer.StoredFingerprint(root));
        }
        finally { Directory.Delete(root, true); }
    }

    [Fact]
    public void RemovalDisablesOnlyThisProfileUntilAnAuthenticatedUnlockReplacesItsIdentity()
    {
        string root = Path.Combine(Path.GetTempPath(), "RemoteDebugger-Removed-" + Guid.NewGuid().ToString("N"));
        try
        {
            var settings = Profile();
            settings.Save(root);
            AgentServer.CreateIdentity(root);
            string original = AgentServer.StoredFingerprint(root)!;
            var store = new SecurityMigrationStore(root);
            const string password = "test protected setup passphrase";
            var setup = ProtectedSetup.Seal(JsonSerializer.SerializeToUtf8Bytes(settings, Json.Options), password, settings.SecurityId);
            File.WriteAllBytes(store.ProtectedSetupPath, JsonSerializer.SerializeToUtf8Bytes(setup, Json.Options));
            string connection = Path.Combine(root, "controller.connection");
            new RemoteClient(new Connection("PC", 45832, original, "test-grant")).Save(connection);
            new SessionResumeStore(root).Create(original, original, original, original, DateTimeOffset.UtcNow.AddMinutes(1));
            new RestartResumeStore(root, () => "test-boot").Create(original, original, original);

            PrivateAccess.MarkRemoved(root, settings, original);
            Assert.True(PrivateAccess.IsRemoved(root, settings));
            Assert.False(PrivateAccess.IsRemoved(root, Profile()));
            Assert.False(File.Exists(connection));
            Assert.False(File.Exists(Path.Combine(root, "restart-session.resume")));
            Assert.False(File.Exists(Path.Combine(root, "update-session.resume")));
            Assert.Equal(new UnattendedProfile(false), UnattendedSupport.CreateProfile(root, true));
            Assert.Throws<UnauthorizedAccessException>(() => new AgentServer(root, enableInternet: false));
            Assert.True(store.CanUnlock);
            Assert.Throws<CryptographicException>(() => store.Unlock("wrong password"));
            Assert.Equal(original, AgentServer.StoredFingerprint(root));
            Assert.True(PrivateAccess.IsRemoved(root, settings));
            InternetSettings.Import(store.ProtectedSetupPath, root);
            Assert.True(File.Exists(store.PendingSetupPath));
            store.Unlock(password);
            Assert.Equal(settings, InternetSettings.Load(root));
            Assert.NotEqual(original, AgentServer.StoredFingerprint(root));
            PrivateAccess.MarkRemoved(root, settings, original);
            Assert.False(PrivateAccess.IsRemoved(root, settings));
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }
}
