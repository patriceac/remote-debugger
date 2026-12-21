using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The signed installer profile contains only public settings. Each machine
// needs its own approved TLS identity before any private request.
internal sealed record NetworkProfile(string Format, string RelayUrl, string SecurityId, string GroupId, string Signature)
{
    internal const string Kind = "RemoteDebugger.Network.v1";
    private const string Operation = "setup.network";

    internal static NetworkProfile Create(string root)
    {
        // Packaging must not migrate the running client's settings before cutover.
        var saved = JsonSerializer.Deserialize<InternetSettings>(Vault.Read(Path.Combine(root, "internet.dpapi")), Json.Options);
        var settings = saved?.WithoutSecrets() ?? throw new InvalidDataException("A private profile is required.");
        if (PrivateAccess.IsRemoved(root, settings)) throw new UnauthorizedAccessException();
        string proof = new UpdateAdminStore(root).Sign(Safety.Hash(settings.SecurityId), settings.GroupId,
            Operation, Safety.Hash(settings.RelayUrl));
        return new(Kind, settings.RelayUrl, settings.SecurityId, settings.GroupId, proof);
    }

    internal void Import(string root, string authority = UpdateAdminProof.TrustedPublicKey)
    {
        if (Format != Kind) throw new InvalidDataException("Invalid network profile.");
        var incoming = new InternetSettings(RelayUrl, SecurityId: SecurityId, GroupId: GroupId);
        incoming.Validate();
        UpdateAdminProof.Verify(Signature, Safety.Hash(SecurityId), GroupId, Operation, Safety.Hash(RelayUrl), authority);
        var existing = InternetSettings.Load(root);
        if (existing != null && existing != incoming)
            throw new InvalidOperationException("The installer belongs to a different private network.");
        if (existing == null) incoming.Save(root);
        AgentServer.EnsureIdentity(root);
        if (AgentServer.StoredFingerprint(root) == null)
            throw new CryptographicException("Cannot read the existing device identity.");
    }
}
