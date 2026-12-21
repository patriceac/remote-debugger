using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed class SecurityMigrationStore(string root)
{
    public string ProtectedSetupPath => Path.Combine(root, "RemoteDebugger-Protected.rdrelay");
    public string PendingSetupPath => Path.Combine(root, "internet.pending.rdrelay");
    internal bool CanUnlock => File.Exists(PendingSetupPath) ||
        File.Exists(ProtectedSetupPath) && InternetSettings.Load(root) is { } current && PrivateAccess.IsRemoved(root, current);

    // These local migration snapshots held the retired shared relay and pairing keys.
    // The protected installer envelope is retained only for onboarding.
    internal static void RetireLegacyMigration(string root)
    {
        File.Delete(Path.Combine(root, "security-migration.dpapi"));
        File.Delete(Path.Combine(root, "security-relay-prepared.dpapi"));
        string staged = Path.Combine(root, "security-staged", "internet-invitation.dpapi");
        if (File.Exists(staged)) File.Delete(staged);
    }

    public void Unlock(string passphrase)
    {
        if (!CanUnlock) throw new InvalidOperationException("No setup is waiting for authorization.");
        bool pending = File.Exists(PendingSetupPath);
        var envelope = ProtectedSetup.Read(File.ReadAllBytes(pending ? PendingSetupPath : ProtectedSetupPath));
        byte[] plain = envelope.Open(passphrase);
        try
        {
            var settings = JsonSerializer.Deserialize<InternetSettings>(plain, Json.Options) ?? throw new IOException("Invalid internet settings.");
            settings = settings.WithoutSecrets();
            settings.Validate();
            if (!settings.IsProtected) throw new CryptographicException("Invalid protected profile.");
            if (settings.SecurityId != envelope.ProfileId) throw new CryptographicException("Invalid setup identity.");
            if (!pending && !PrivateAccess.IsRemoved(root, settings)) throw new CryptographicException("Invalid setup identity.");
            settings.Save(root);
            if (pending) File.Move(PendingSetupPath, ProtectedSetupPath, true);
            PrivateAccess.Reactivate(root, settings);
            AgentServer.EnsureIdentity(root);
        }
        finally { CryptographicOperations.ZeroMemory(plain); }
    }
}
