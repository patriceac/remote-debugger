using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

public sealed class ProtectedSetupImportTests
{
    [Fact]
    public void MigrationStripsSharedKeysButKeepsTheReceiverIdentity()
    {
        string root = Path.Combine(Path.GetTempPath(), "RemoteDebugger-Session-" + Guid.NewGuid().ToString("N"));
        try
        {
            var old = new InternetSettings("https://relay.example", new string('a', 64), new string('b', 64), Guid.NewGuid().ToString("N"));
            AgentServer.CreateIdentity(root);
            string? fingerprint = AgentServer.StoredFingerprint(root);
            foreach (string file in new[] { "internet.dpapi", "security-migration.dpapi", "security-relay-prepared.dpapi" })
                Vault.Save(Path.Combine(root, file), JsonSerializer.SerializeToUtf8Bytes(old, Json.Options));
            var clean = InternetSettings.Load(root)!;
            Assert.Equal(old.WithoutSecrets(), clean);
            Assert.Null(clean.AccessKey);
            Assert.Null(clean.PairingKey);
            Assert.Equal(Safety.Hash(old.AccessKey!.ToUpperInvariant()), clean.GroupId);
            Assert.True(File.Exists(Path.Combine(root, "security-migration.dpapi")));
            InternetSettings.CommitMigration(root);
            Assert.Equal(clean, JsonSerializer.Deserialize<InternetSettings>(Vault.Read(Path.Combine(root, "internet.dpapi")), Json.Options));
            Assert.False(File.Exists(Path.Combine(root, "security-migration.dpapi")));
            Assert.False(File.Exists(Path.Combine(root, "security-relay-prepared.dpapi")));
            // Replay after the profile was replaced but cleanup was interrupted.
            byte[] committed = File.ReadAllBytes(Path.Combine(root, "internet.dpapi"));
            Vault.Save(Path.Combine(root, "security-migration.dpapi"), [1]);
            PrivateAccess.MarkRemoved(root, clean, fingerprint!);
            InternetSettings.CommitMigration(root);
            Assert.True(PrivateAccess.IsRemoved(root, clean));
            Assert.False(File.Exists(Path.Combine(root, "security-migration.dpapi")));
            Assert.Equal(committed, File.ReadAllBytes(Path.Combine(root, "internet.dpapi")));
            Assert.Equal(fingerprint, AgentServer.StoredFingerprint(root));
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }

    [Fact]
    public void EncryptedImportWaitsForPassphrasePreservesExistingAccessAndRemembersUnlock()
    {
        string root = Path.Combine(Path.GetTempPath(), "RemoteDebugger-Protected-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        try
        {
            var previous = new InternetSettings("https://relay.example", SecurityId: Guid.NewGuid().ToString("N"), GroupId: new string('A', 64));
            previous.Save(root);
            var current = new InternetSettings(previous.RelayUrl, new string('c', 64), new string('d', 64), Guid.NewGuid().ToString("N"));
            const string password = "several randomly selected test words";
            var envelope = ProtectedSetup.Seal(JsonSerializer.SerializeToUtf8Bytes(current, Json.Options), password, current.SecurityId);
            string profile = Path.Combine(root, "new.rdrelay");
            File.WriteAllBytes(profile, JsonSerializer.SerializeToUtf8Bytes(envelope, Json.Options));
            InternetSettings.Import(profile, root);
            Assert.Equal(previous, InternetSettings.Load(root));
            var store = new SecurityMigrationStore(root);
            Assert.True(File.Exists(store.PendingSetupPath));
            Assert.Throws<CryptographicException>(() => store.Unlock("wrong password"));
            Assert.Equal(previous, InternetSettings.Load(root));
            store.Unlock(password);
            Assert.Equal(current.WithoutSecrets(), InternetSettings.Load(root));
            Assert.True(AgentServer.ValidPrivateIdentity(AgentServer.StoredFingerprint(root)));
            Assert.False(File.Exists(store.PendingSetupPath));
            InternetSettings.Import(profile, root);
            Assert.False(File.Exists(store.PendingSetupPath));
            File.WriteAllBytes(profile, JsonSerializer.SerializeToUtf8Bytes(previous, Json.Options));
            Assert.Throws<ArgumentException>(() => InternetSettings.Import(profile, root));
            Assert.Equal(current.WithoutSecrets(), InternetSettings.Load(root));
        }
        finally { Directory.Delete(root, true); }
    }
}
