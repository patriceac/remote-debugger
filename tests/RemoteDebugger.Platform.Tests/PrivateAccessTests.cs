using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class PrivateAccessTests
{
    private static InternetSettings Profile() => new("https://relay.example", new string('A', 64),
        new string('B', 64), Guid.NewGuid().ToString("N"));

    [Fact]
    public async Task CheckSendsOnlyTheProtectedReceiverIdentityAndControllerRole()
    {
        var settings = Profile();
        string fingerprint = new('c', 64);
        using var request = PrivateAccess.Request(settings, fingerprint, true);
        Assert.Equal("https://relay.example/v1/access", request.RequestUri!.AbsoluteUri);
        Assert.Equal("POST", request.Method.Method);
        Assert.Equal("Bearer " + settings.AccessKey, request.Headers.Authorization!.ToString());
        Assert.True(request.Headers.CacheControl!.NoStore);
        Assert.Equal(Json.Text(new { fingerprint = fingerprint.ToUpperInvariant(), mobile = true }),
            await request.Content!.ReadAsStringAsync());
        Assert.Throws<ArgumentException>(() => PrivateAccess.Request(settings with { SecurityId = "" }, fingerprint, false));
        Assert.Throws<ArgumentException>(() => PrivateAccess.Request(settings, "", false));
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
            Assert.False(UnattendedSupport.CreateProfile(root, true).Enabled);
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
