#if RD_NATIVE_DESKTOP
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// One instance per CLI invocation. Keep credentials and the live pairing
// transport inside the same Windows APIs as the interactive client.
internal sealed class NativeCliPlatform
{
    private RemoteClient? pairing;
    private bool privateProfile;
    private RemoteClient Pairing => pairing ?? throw new InvalidOperationException("No pairing in progress.");

    internal object? Invoke(NativeStartup.Job job, JsonElement request, CancellationTokenSource ct) =>
        InvokeAsync(job, request, ct.Token).GetAwaiter().GetResult();

    private async Task<object?> InvokeAsync(NativeStartup.Job job, JsonElement request, CancellationToken ct)
    {
        string root = job.Root ?? Vault.DefaultRoot;
        switch (request.Str("action"))
        {
            case "localEnrollment":
                new UpdateAdminStore(Vault.DefaultRoot).RequireController();
                return new
                {
                    fingerprint = AgentServer.StoredFingerprint(Vault.DefaultRoot) ?? throw new InvalidOperationException("No local identity."),
                    updater = File.ReadAllText(WindowsFeed.Enrolled)
                };
            case "updaterStatus":
                return await UpdaterEnrollment.StatusAsync(Vault.DefaultRoot, ct);
            case "checkNow":
                var local = new Peer(Environment.MachineName, "127.0.0.1", 45832, request.Str("fingerprint"));
                return await RemoteClient.ForDiscoveredPeer(local, Vault.DefaultRoot, directOnly: true)
                    .AdminRequestAsync("admin.checkNow", ct, new { updater = request.Str("updater") });
            case "reactivate":
                if (InternetSettings.Load(root) is { } profile) PrivateAccess.Reactivate(root, profile);
                return null;
            case "identity":
                return new { name = Environment.MachineName, fingerprint = AgentServer.StoredFingerprint(root) };
            case "approve":
                var device = request.GetProperty("device").Deserialize<ControllerRoster.Row>(Json.Options)
                    ?? throw new InvalidDataException("Missing device.");
                await ControllerRoster.ApproveAsync(root, device, ct);
                return null;
            case "authorizeWake":
                new UpdateAdminStore(root).RequireController();
                return InternetSettings.Load(root) == null ? null : Path.GetFullPath(root);
            case "sendLanWake":
                return await WakeOnLan.SendAsync(job.Mac, job.Address, job.Port, ct);
            case "stageAdmin":
                new UpdateAdminStore(root).Import(job.File);
                return null;
            case "disableAdmin":
                return new UpdateAdminStore(root).Disable();
            case "signProfile":
                return NetworkProfile.Create(root);
            case "importProfile":
                InternetSettings.Import(job.File, root);
                return null;
            case "status":
            case "provision":
                var status = request.Str("action") == "status"
                    ? await SupportPlatform.GetStatusAsync(ct) : await SupportPlatform.ProvisionAsync(ct);
                return new { status, receipt = SupportPlatformPaths.ProvisioningReceiptPath };
            case "discover":
                new UpdateAdminStore(root).RequireController();
                return await Program.DiscoverPeersAsync(InternetSettings.Load(root),
                    deadline => Discovery.FindAsync(request.Int("milliseconds"), ct, root, deadline),
                    (current, token) => current.FindAsync(token, root), ct);
            case "nearby":
                privateProfile = InternetSettings.Load(root) != null;
                return new
                {
                    @private = privateProfile, privateLanError = UiText.PrivateLanPeerNeedsUpdate,
                    peers = await Discovery.FindAsync(request.Int("milliseconds"), ct, root)
                };
            case "pair":
                var peer = request.GetProperty("peer").Deserialize<Peer>(Json.Options)
                    ?? throw new InvalidDataException("Missing pairing target.");
                string pin = request.Str("pin");
                if (pin.Length > 0 && !Safety.Equal(peer.Fingerprint, pin))
                    throw new System.Security.Authentication.AuthenticationException("The selected device's identity changed.");
                pairing = new RemoteClient(InternetSettings.Target(peer, root)) { AdminRoot = root };
                string secret = privateProfile ? "" : (await Console.In.ReadLineAsync(ct) ?? "").Trim();
                await pairing.PairAsync(secret, ct);
                return pairing.Connection.RelayUrl.Length > 0;
            case "preferDirect":
                var endpoints = await Pairing.GetDirectEndpointsAsync(ct);
                await Pairing.TryPreferDirectAsync(endpoints, ct);
                return null;
            case "saveConnection":
                string path = job.Connection ?? RemoteClient.DefaultPath;
                Pairing.Save(path);
                return path;
            default:
                throw new InvalidDataException("Unknown platform operation.");
        }
    }
}
#endif
