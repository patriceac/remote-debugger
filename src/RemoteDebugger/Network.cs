using System.Buffers.Binary;
using System.Collections.Concurrent;
using System.Drawing;
using System.Net;
using System.Net.NetworkInformation;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using AdaptiveFrameRate = RemoteDebugger.NativePacing;
using BulkTransfer = RemoteDebugger.NativeTransfer;
using TcpClient = RemoteDebugger.NativeTcp;
using TcpListener = RemoteDebugger.NativeTcpListener;
using UdpClient = RemoteDebugger.NativeUdp;
using RpcConnectionPool = RemoteDebugger.NativeRpcPool;
using Wire = RemoteDebugger.NativeRpc;
#else
using IdlePolicy = RemoteDebugger.Core.StreamPolicy;
#endif

namespace RemoteDebugger;

public static class Vault
{
    public static string DefaultRoot => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "RemoteDebugger");
    public static void Save(string path, byte[] data)
        => SaveProtected(path, ProtectedData.Protect(data, null, DataProtectionScope.CurrentUser));

    internal static void SaveProtected(string path, byte[] encrypted)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        var temp = path + "." + Guid.NewGuid().ToString("N");
        if (Path.GetFileName(path) is "internet.dpapi" or "profile.dpapi")
        {
            using (var stream = new FileStream(temp, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            {
                stream.Write(encrypted);
                stream.Flush(true);
            }
            UpdateTrial.Replace(temp, path);
        }
        else
        {
            File.WriteAllBytes(temp, encrypted);
            File.Move(temp, path, true);
        }
    }
    public static byte[] Read(string path) => ProtectedData.Unprotect(File.ReadAllBytes(path), null, DataProtectionScope.CurrentUser);
}
public sealed record Peer(string Name, string Host, int Port, string Fingerprint, string SupportId = "", string Platform = "")
{
    internal bool IsAndroid => Platform == "android";
    internal bool HasEndpoint => !string.IsNullOrWhiteSpace(Host);
}
public sealed record DirectEndpoint(string Host, int Port);
public sealed record Connection(
    string Host,
    int Port,
    string Fingerprint,
    string Token,
    string RelayUrl = "",
    string DirectHost = "",
    int DirectPort = 0,
    DirectEndpoint? WanEndpoint = null,
    string Platform = "")
{
    // Never use the managed image for a grant bound to the Rust viewer.
    [System.Text.Json.Serialization.JsonIgnore(Condition = System.Text.Json.Serialization.JsonIgnoreCondition.WhenWritingNull)]
    public string? NativeLease { get; init; }
    internal bool IsAndroid => Platform == "android";
    internal DirectEndpoint? TemporaryWan { get; init; }
    // Runtime only. A reverse channel belongs to a single authenticated phone session.
    internal PhoneWan? PhoneWan { get; init; }
}

public static class Discovery
{
    public const int Port = 45833;
    public const string Query = "REMOTEDEBUGGER_DISCOVER_V2";
    internal sealed record Authorization(string Nonce, string Binary, string Proof, MobileController? Mobile = null, string? Discovery = null);
    internal static string Identity => Safety.Hash(Query);
    // A late UDP reply can hit a closed peer. The next receive may report that error.
    internal static bool PeerClosed(SocketException ex) =>
        ex.SocketErrorCode is SocketError.ConnectionReset or SocketError.ConnectionRefused;

    public static async Task<List<Peer>> FindAsync(int milliseconds = 2500, CancellationToken ct = default,
        string? controllerRoot = null, CancellationToken deadline = default)
    {
        controllerRoot ??= Vault.DefaultRoot;
        var authority = new UpdateAdminStore(controllerRoot);
        authority.RequireController();
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct, deadline);
        string? discovery = await PrivateAccess.DiscoveryTicketAsync(controllerRoot, timeout.Token);
#if RD_NATIVE_DESKTOP
        return await PeerDiscovery.ProbeAsync(milliseconds, timeout.Token, ct, nonce =>
            JsonSerializer.SerializeToUtf8Bytes(new Authorization(nonce, ExecutableIdentity.Sha256,
                authority.Sign(nonce, Identity, "support.discover", ExecutableIdentity.Sha256), Discovery: discovery), Json.Options))
            .ConfigureAwait(false);
#else
        using var udp = new UdpClient(AddressFamily.InterNetwork) { EnableBroadcast = true };
        udp.Client.Bind(new IPEndPoint(IPAddress.Any, 0));
        var endpoints = new HashSet<string> { "255.255.255.255" };
        var localAddresses = new HashSet<IPAddress>();
        foreach (var nic in NetworkInterface.GetAllNetworkInterfaces().Where(x => x.OperationalStatus == OperationalStatus.Up))
        foreach (var u in nic.GetIPProperties().UnicastAddresses.Where(x => x.Address.AddressFamily == AddressFamily.InterNetwork))
        {
            localAddresses.Add(u.Address);
            var ip = u.Address.GetAddressBytes(); var mask = u.IPv4Mask.GetAddressBytes();
            endpoints.Add(new IPAddress(ip.Zip(mask, (a, b) => (byte)(a | ~b)).ToArray()).ToString());
        }
        foreach (string ep in endpoints) try { await udp.SendAsync(Encoding.UTF8.GetBytes(Query), new IPEndPoint(IPAddress.Parse(ep), Port), timeout.Token); } catch (SocketException) { }
        timeout.CancelAfter(milliseconds);
        var peers = new Dictionary<string, Peer>();
        var challenges = new HashSet<string>();
        var pendingPeers = new Dictionary<string, string>();
        while (!timeout.IsCancellationRequested)
        {
            try
            {
                var r = await udp.ReceiveAsync(timeout.Token);
                // Answering our own challenge would make the local receiver redeem a discovery ticket.
                if (r.Buffer.Length > 2048 || !PeerDiscoveryPolicy.IsRemoteAddress(r.RemoteEndPoint.Address, localAddresses)) continue;
                try
                {
                    using var message = JsonDocument.Parse(r.Buffer);
                    if (message.RootElement.TryGetProperty("peer", out var peerJson))
                    {
                        string responseNonce = message.RootElement.Str("nonce");
                        string endpoint = r.RemoteEndPoint.ToString();
                        if (!pendingPeers.TryGetValue(endpoint, out var expected) || responseNonce != expected) continue;
                        pendingPeers.Remove(endpoint);
                    }
                    else
                    {
                    if (message.RootElement.TryGetProperty("nonce", out var challenge))
                    {
                        string nonce = challenge.GetString() ?? "";
                        if (PairingExchange.ValidHash(nonce) && challenges.Count < 128 && challenges.Add(nonce))
                        {
                            pendingPeers[r.RemoteEndPoint.ToString()] = nonce;
                            await udp.SendAsync(JsonSerializer.SerializeToUtf8Bytes(new Authorization(nonce, ExecutableIdentity.Sha256,
                                authority.Sign(nonce, Identity, "support.discover", ExecutableIdentity.Sha256), Discovery: discovery), Json.Options), r.RemoteEndPoint, timeout.Token);
                        }
                        continue;
                    }
                    continue;
                    }
                    var p = peerJson.Deserialize<Peer>(Json.Options);
                    if (p != null && p.Port is > 0 and < 65536 && PairingExchange.ValidHash(p.Fingerprint) && p.Name is { Length: > 0 and <= 128 } && p.SupportId != null)
                    {
                        string supportId = p.SupportId;
                        if (supportId.Length > 0)
                        {
                            try { supportId = InternetSettings.DisplayId(InternetSettings.SessionId(supportId)); }
                            catch (ArgumentException) { continue; }
                        }
                        peers[r.RemoteEndPoint.Address.ToString()] = p with { Host = r.RemoteEndPoint.Address.ToString(), SupportId = supportId };
                    }
                }
                catch (Exception ex) when (ex is JsonException or InvalidOperationException) { }
            }
            catch (SocketException ex) when (PeerClosed(ex)) { }
            catch (OperationCanceledException) when (timeout.IsCancellationRequested) { break; }
        }
        // A shared discovery deadline can expire after valid replies have arrived.
        ct.ThrowIfCancellationRequested();
        return PeerDiscovery.DistinctPeers(peers.Values);
#endif
    }
}

internal sealed record PeerDiscoveryResult(IReadOnlyList<Peer> Peers, bool UsedLanFallback);

#if !RD_NATIVE_DESKTOP
internal static class PeerDiscovery
{
    internal static bool IsLocalPeer(Peer peer, string? localSupportId, string? localFingerprint = null)
    {
        if (PairingExchange.ValidHash(localFingerprint) && string.Equals(peer.Fingerprint, localFingerprint, StringComparison.OrdinalIgnoreCase)) return true;
        if (string.IsNullOrWhiteSpace(localSupportId)) return false;
        return string.Equals(peer.SupportId, localSupportId, StringComparison.OrdinalIgnoreCase)
            || string.Equals(peer.Host, localSupportId, StringComparison.OrdinalIgnoreCase);
    }

    internal static List<Peer> DistinctPeers(IEnumerable<Peer> peers)
    {
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var result = new List<Peer>();
        foreach (var peer in peers)
        {
            string identity = peer.Fingerprint.Length == 64
                ? $"fingerprint:{peer.Fingerprint}"
                : $"endpoint:{peer.Host}:{peer.Port}";
            string invitation = "invitation:" + peer.SupportId;
            if (!seen.Contains(identity) && (peer.SupportId.Length == 0 || !seen.Contains(invitation)))
            {
                seen.Add(identity);
                if (peer.SupportId.Length > 0) seen.Add(invitation);
                result.Add(peer);
            }
        }
        return result;
    }

    internal static async Task<PeerDiscoveryResult> FindKnownAsync(IEnumerable<string> fingerprints, List<Peer> direct,
        Func<CancellationToken, Task<List<Peer>>> lanDiscovery, Func<CancellationToken, Task<List<Peer>>> relayDiscovery, CancellationToken ct)
    {
        var missing = fingerprints.ToHashSet(StringComparer.OrdinalIgnoreCase);
        missing.ExceptWith(direct.Select(p => p.Fingerprint));
        foreach (bool relay in new[] { false, true })
        {
            ct.ThrowIfCancellationRequested();
            if (missing.Count == 0) break;
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            timeout.CancelAfter(TimeSpan.FromSeconds(3));
            try
            {
                var discover = relay ? relayDiscovery : lanDiscovery;
                foreach (var peer in await discover(timeout.Token).ConfigureAwait(false))
                    if (missing.Remove(peer.Fingerprint)) direct.Add(peer);
            }
            catch (Exception) when (!ct.IsCancellationRequested)
            {
                if (relay) return new(DistinctPeers(direct), true);
            }
        }
        ct.ThrowIfCancellationRequested();
        return new(DistinctPeers(direct), false);
    }

    public static async Task<PeerDiscoveryResult> FindAsync(
        bool privateInternet,
        Func<CancellationToken, Task<List<Peer>>> lanDiscovery,
        Func<CancellationToken, Task<List<Peer>>> relayDiscovery,
        CancellationToken ct = default)
    {
        if (!privateInternet) return new(DistinctPeers(await lanDiscovery(ct).ConfigureAwait(false)), false);
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(3));
        async Task<List<Peer>> Find(Func<CancellationToken, Task<List<Peer>>> discover)
        {
            try { return await discover(deadline.Token).ConfigureAwait(false); }
            catch (Exception) when (!ct.IsCancellationRequested) { return []; }
        }
        async Task<(List<Peer> Peers, bool Failed)> FindRelay()
        {
            try { return (await relayDiscovery(deadline.Token).ConfigureAwait(false), false); }
            catch (Exception) when (!ct.IsCancellationRequested) { return (new List<Peer>(), true); }
        }
        var lan = Find(lanDiscovery);
        var relay = FindRelay();
        await Task.WhenAll(lan, relay).ConfigureAwait(false);
        ct.ThrowIfCancellationRequested();
        return new(DistinctPeers(lan.Result.Concat(relay.Result.Peers)), relay.Result.Failed);
    }

    internal static Peer? Rebind(Peer previous, IEnumerable<Peer> peers) => peers.FirstOrDefault(peer =>
        previous.Fingerprint.Length == 64
            ? string.Equals(previous.Fingerprint, peer.Fingerprint, StringComparison.OrdinalIgnoreCase)
            : previous.SupportId.Length > 0
                ? string.Equals(previous.SupportId, peer.SupportId, StringComparison.OrdinalIgnoreCase)
                : PeerDiscoveryPolicy.IsSameEndpoint(previous.Host, previous.Port, peer.Host, peer.Port));
}
#endif

public sealed partial class AgentServer : IDisposable
{
    private readonly object transportLock = new();
    private TcpListener? listener;
    private TcpListener NetworkListener => listener ?? throw new InvalidOperationException("This agent uses a desktop pipe.");
    private UdpClient? discovery;
    private bool privateNetworkEnabled;
    private long transportGeneration;
    private readonly X509Certificate2 certificate;
    private readonly CancellationTokenSource stop = new();
    private readonly SemaphoreSlim slots = new(12);
    private readonly ConcurrentDictionary<string, CancellationTokenSource> running = new();
    private readonly ConcurrentDictionary<string, (string Signature, Lazy<Task<Reply>> Job)> requests = new();
    private readonly object authLock = new();
    private CancellationTokenSource grantLifetime = new();
    private CancellationTokenSource supportLifetime = new();
    private readonly string authPath;
    private readonly string securityRoot;
    private string tokenHash = "";
    private string controllerBinaryHash = "";
    private string? controllerMobileKey;
    private bool updateOnly;
#if RD_NATIVE_DESKTOP
    private readonly NativeReceiverSession session;
#else
    private readonly SupportSession session;
#endif
    private readonly UpdateActivity receiverActivity = new();
    private readonly AutomaticWan automaticWan = new();
    private readonly SessionResumeStore resumeStore;
    private readonly AgentUpdateService updates;
    private readonly bool ownsMaintenance;
    private readonly SemaphoreSlim updateGate = new(1, 1);
    private readonly SemaphoreSlim supportGate = new(1, 1);
    private ResumableSession? resumed;
    private bool resumeAccepted;
    private readonly SemaphoreSlim pairingSlot = new(1, 1);
    private int disposed;
    private int terminating;
    private int started;
    private int listening;
    private volatile bool supportEnabled;
    private bool observedSupportPermission;
    private readonly DesktopStreamSender streamSender;
    private void WakeCapture(bool force = true) => streamSender.WakeCapture(force);
    public PairingGate Pairing { get; } = new();
    public Operations Operations { get; }
    public string Fingerprint => certificate.GetCertHashString(HashAlgorithmName.SHA256);
    private static string CertificatePath(string root) => Path.Combine(root, "identity.pfx.dpapi");

    internal static void EnsureIdentity(string root)
    {
        if (!File.Exists(CertificatePath(root))) CreateIdentity(root);
    }

    internal static void CreateIdentity(string root)
    {
#if RD_NATIVE_DESKTOP
        byte[] pfx = UpdateAdminProof.Query(0, new { });
#else
        using var rsa = RSA.Create(3072);
        var req = new CertificateRequest("CN=RemoteDebugger", rsa, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        using var generated = req.CreateSelfSigned(DateTimeOffset.UtcNow.AddDays(-1), DateTimeOffset.UtcNow.AddYears(5));
        byte[] pfx = generated.Export(X509ContentType.Pfx);
#endif
        try { Vault.Save(CertificatePath(root), pfx); }
        finally { CryptographicOperations.ZeroMemory(pfx); }
    }

    internal static X509Certificate2 LoadIdentity(string root, bool forTls = false)
    {
        byte[] pfx = Vault.Read(CertificatePath(root));
        // Schannel needs a Windows key container. Signing a proof does not.
        try { return new X509Certificate2(pfx, (string?)null, forTls ? X509KeyStorageFlags.UserKeySet : X509KeyStorageFlags.EphemeralKeySet); }
        finally { CryptographicOperations.ZeroMemory(pfx); }
    }

    // The local receiver can be switched off, leaving no live invitation to filter by.
    internal static string? StoredFingerprint(string root)
    {
        string path = CertificatePath(root);
        if (!File.Exists(path)) return null;
        try
        {
#if RD_NATIVE_DESKTOP
            return Encoding.ASCII.GetString(UpdateAdminProof.Query(9, new { root = Path.GetFullPath(root) }));
#else
            using var cert = LoadIdentity(root);
            return cert.GetCertHashString(HashAlgorithmName.SHA256);
#endif
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException) { return null; }
    }
    public int Port { get; }
    public bool IsListening => Volatile.Read(ref listening) != 0 && Volatile.Read(ref disposed) == 0;
    public bool Paired { get { lock (authLock) return tokenHash.Length != 0; } }
    public AgentUpdateProgress UpdateProgress => updates.Progress;
    public InternetAgent? Internet { get; private set; }
    public bool SupportEnabled => supportEnabled;
    public event Action<string>? Status;
    public event Action<AgentStopReason>? TerminationRequested;
    public SupportSessionSnapshot Session => session.Snapshot;
    internal static bool RequestsScreenLock(Request request) =>
        request.Operation == "screen.lock" || (request.Operation is "session.disconnect" or "session.end") &&
        request.Args.ValueKind == JsonValueKind.Object && request.Args.TryGetProperty("lockScreen", out var value) && value.ValueKind == JsonValueKind.True;

    public AgentServer(string root, int port = 45832, bool loopbackOnly = false, bool enableInternet = true, bool enableAdminMaintenance = true, MaintenanceSession? maintenance = null, bool reuseInvitation = false, bool isolateLoopbackDiscovery = false)
    {
        session = new(updating: () => updateOnly || resumed != null || UpdateProgress.Stage is not ("idle" or "complete"),
            activity: loopbackOnly ? null : receiverActivity.Set);
        streamSender = new(session.Observe, text => Status?.Invoke(text),
            () => desktopTransport != null && restartAuthorization != null, ContinueDesktopScreenAsync, () => Session);
        securityRoot = root;
        var settings = InternetSettings.Load(root);
        privateProfile = settings?.IsProtected == true ? settings : null;
        if (UnattendedSupport.IsPresence && privateProfile == null)
            throw new UnauthorizedAccessException("Machine presence requires an enrolled private device.");
        if (privateProfile != null && PrivateAccess.IsRemoved(root, privateProfile))
            throw new UnauthorizedAccessException("This device must be enrolled again.");
        supportEnabled = !new UpdateAdminStore(root).IsAdmin || AdminMaintenancePreference.Load(root);
        observedSupportPermission = supportEnabled;
        resumeStore = new(root);
        desktopTransport = UnattendedSupport.TakeDesktopTransport();
        // The protected broker already checked the boot for this returning grant.
        restartStore = desktopTransport?.BootId is { } bootId ? new(root, () => bootId) : new(root);
        Directory.CreateDirectory(root); Port = port; authPath = Path.Combine(root, "agent.auth");
        EnsureIdentity(root);
        certificate = LoadIdentity(root, forTls: desktopTransport == null);
        // A normal launch always starts a new support session. Persisted grants from
        // older versions must never silently grant access on a fresh launch.
        if (File.Exists(authPath)) Vault.Save(authPath, []);
        string[] launchArguments = Environment.GetCommandLineArgs(); int resumeIndex = Array.IndexOf(launchArguments, "--resume-update");
        if (resumeIndex >= 0 && resumeIndex + 1 < launchArguments.Length)
            resumed = resumeStore.Restore(launchArguments[resumeIndex + 1]);
        if (launchArguments.Contains("--resume-restart") || launchArguments.Contains("--startup") || desktopTransport?.PendingRestartBinding != null)
            restartAuthorization = restartStore.Restore(static () => ExecutableIdentity.Sha256, UnattendedSupport.CancelledRestartId);
        if (UnattendedSupport.IsWorker) restartAuthorization = UnattendedSupport.ReturningRestart;
        if (!supportEnabled) { resumed = null; restartAuthorization = null; }
        if (!CanRestoreController(privateProfile != null, resumed?.ControllerFingerprint)) resumed = null;
        if (!CanRestoreController(privateProfile != null, restartAuthorization?.ControllerFingerprint)) restartAuthorization = null;
        var handoff = UnattendedSupport.TakeHandoff();
        bool restoreDesktop = supportEnabled && handoff != null && handoff.ExpiresUtc > DateTimeOffset.UtcNow &&
            handoff.ExpiresUtc <= DateTimeOffset.UtcNow.AddMinutes(10) && Safety.Equal(handoff.Fingerprint, Fingerprint) &&
            Safety.Equal(handoff.BinaryHash, ExecutableIdentity.Sha256) && PairingExchange.ValidHash(handoff.GrantHash) &&
            PairingExchange.ValidHash(handoff.ControllerHash) &&
            CanRestoreController(privateProfile != null, handoff.ControllerFingerprint);
        if (IsServiceDesktop && (privateProfile == null || handoff != null || resumed != null ||
            restartAuthorization != null || desktopTransport!.DesktopProcess.ProcessId != Environment.ProcessId))
            throw new UnauthorizedAccessException("Unexpected service desktop registration.");
        if (desktopTransport is { PendingRestartBinding: { } pending })
        {
            // The pipe alone grants nothing. Restore the user's own DPAPI state
            // and keep resumeAccepted false until the controller proves its ticket.
            if (!NativeStandby.Installed || UnattendedSupport.IsWorker || desktopTransport.DesktopProcess.ProcessId != Environment.ProcessId ||
                privateProfile == null || handoff != null || resumed != null ||
                restartAuthorization?.MatchesPending(pending, Fingerprint, desktopTransport.BootId, DateTimeOffset.UtcNow) != true)
                throw new UnauthorizedAccessException("The pending restart does not match this desktop.");
        }
        else if (desktopTransport is { ServiceOwned: false } && !restoreDesktop)
            throw new UnauthorizedAccessException("The registered desktop handoff does not match this support session.");
        if (resumed != null)
        {
            tokenHash = resumed.GrantHash; controllerBinaryHash = resumed.ControllerHash;
            controllerFingerprint = resumed.ControllerFingerprint;
            updateOnly = resumed.UpdateOnly;
            session.Pair(Safety.Equal(controllerBinaryHash, ExecutableIdentity.Sha256));
        }
        else if (restartAuthorization is { } restart)
        {
            tokenHash = restart.GrantHash; controllerBinaryHash = restart.ControllerHash;
            controllerFingerprint = restart.ControllerFingerprint;
            resumeAccepted = restoreDesktop && Safety.Equal(handoff!.GrantHash, restart.GrantHash) &&
                handoff.ControllerFingerprint == controllerFingerprint &&
                Safety.Equal(handoff.AcceptedRestartTicketHash ?? "", restart.TicketHash);
            session.Pair(Safety.Equal(controllerBinaryHash, ExecutableIdentity.Sha256), resumeAccepted ? handoff!.StartedUtc : null);
            session.AwaitRestart(restart.ExpiresUtc);
            if (!resumeAccepted) session.Disconnect();
        }
        else if (restoreDesktop)
        {
            tokenHash = handoff!.GrantHash; controllerBinaryHash = handoff.ControllerHash; updateOnly = handoff.UpdateOnly;
            controllerFingerprint = handoff.ControllerFingerprint;
            session.Pair(Safety.Equal(controllerBinaryHash, ExecutableIdentity.Sha256), handoff.StartedUtc);
        }
        else { resumeStore.Clear(); restartStore.Clear(); }
        ownsMaintenance = maintenance == null;
        // The session-zero owner already pruned this shared history. A sign-in
        // helper still enforces retention on its first record.
        Operations = new Operations(root, maintenance, deferHistoryPrune: UnattendedSupport.IsWorker && desktopTransport is { ServiceOwned: true });
        if (!UnattendedSupport.IsWorker)
            Operations.Clipboard = new DesktopClipboard(() => Session.Connected && Session.Ready && !stop.IsCancellationRequested);
        Operations.Maintenance.SetEnabled(supportEnabled && !UnattendedSupport.ScreenOnly);
        updates = new AgentUpdateService(root, (context, ct) =>
        {
            ct.ThrowIfCancellationRequested();
            var reconnect = PrepareUpdateReconnect(context.Controller.Sha256, DateTimeOffset.UtcNow.AddMinutes(10));
            return Task.FromResult(new UpdateReconnectGrant(reconnect.Ticket, reconnect.ExpiresUtc));
        }, () => Fingerprint);
        updates.UpdateRestartRequested += () =>
        {
            // Planned replacement preserves the bounded reconnect grant. Explicit
            // termination takes the cancellation path below instead.
            if (Interlocked.CompareExchange(ref terminating, 2, 0) != 0) return;
            Dispose(); TerminationRequested?.Invoke(AgentStopReason.UpdateReplacement);
        };
        privateNetworkEnabled = !loopbackOnly || desktopTransport != null;
        if (desktopTransport == null && !nativeReceiver)
        {
            var address = loopbackOnly ? IPAddress.Loopback : IPAddress.Any;
            listener = new TcpListener(address, port);
            discovery = new UdpClient(new IPEndPoint(address, loopbackOnly && isolateLoopbackDiscovery ? 0 : Discovery.Port));
        }
        if (enableInternet && settings != null)
        {
            Internet = new InternetAgent(root, settings, reuseInvitation || desktopTransport != null || restoreDesktop || resumed != null || restartAuthorization != null, AcceptInternetAsync, Fingerprint);
            if (privateProfile != null) Internet.Removed += OnPrivateRemoval;
        }
    }
    internal DesktopHandoff? DesktopHandoff()
    {
        lock (authLock) return supportEnabled && Paired && controllerMobileKey == null && Session.HasPaired &&
            (privateProfile == null || AccessCurrent(false)) && (restartAuthorization == null || resumeAccepted)
            ? new(Fingerprint, tokenHash, controllerBinaryHash, ExecutableIdentity.Sha256, DateTimeOffset.UtcNow.AddMinutes(10), updateOnly,
                resumeAccepted ? restartAuthorization?.TicketHash : null, Session.StartedUtc, controllerFingerprint)
            : null;
    }
    public void Start()
    {
        lock (transportLock)
        {
            ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
            if (Volatile.Read(ref started) != 0) throw new InvalidOperationException("The agent listener has already started.");
            if (SupportEnabled && !Paired)
            {
                if (privateProfile != null) Pairing.OpenPrivate();
                else Pairing.Open();
            }
            Volatile.Write(ref started, 1);
            if (desktopTransport is { } desktop)
            {
                Volatile.Write(ref listening, 1);
                _ = AcceptDesktopAsync(desktop);
            }
            else if (nativeReceiver) Volatile.Write(ref listening, 1);
            else
            {
                NetworkListener.Start();
                StartTransportLoopsLocked();
            }
        }
        _ = Task.Run(WatchSessionAsync);
        if (privateProfile != null) _ = Task.Run(WatchPrivateAccessAsync);
        Status?.Invoke("Agent ready for pairing; access is visible in this window.");
        if (desktopTransport == null)
        {
            Internet?.SetEnabled(SupportEnabled);
            if (!nativeReceiver) Internet?.Start();
        }
        _ = Task.Run(() => StartMaintenanceAsync());
    }

    public Task SetAdminMaintenanceEnabledAsync(bool enabled, CancellationToken ct = default) => SetSupportEnabledAsync(enabled, ct);

    private async Task SetSupportEnabledAsync(bool? requested, CancellationToken ct)
    {
        await supportGate.WaitAsync(ct);
        try
        {
        ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
        bool enabled = !new UpdateAdminStore(securityRoot).IsAdmin || (requested ?? AdminMaintenancePreference.Load(securityRoot));
        lock (authLock)
        {
            if (privateRemoved != 0) return;
            if (enabled && !supportEnabled) supportLifetime = new();
            supportEnabled = enabled;
            if (!enabled)
            {
                supportLifetime.Cancel();
                Internet?.SetEnabled(false);
                Operations.Maintenance.SetEnabled(false);
                session.ResetForPairing(); Revoke();
            }
            else if (!Paired)
            {
                if (privateProfile != null) Pairing.OpenPrivate(); else Pairing.Open();
            }
        }
        Internet?.SetEnabled(enabled);
        Operations.Maintenance.SetEnabled(enabled && !UnattendedSupport.ScreenOnly);
        if (!enabled)
        {
            await updateGate.WaitAsync(ct);
            try
            {
                await updates.CancelActiveAsync(ct);
                await CancelPlannedPowerAsync(ct);
            }
            finally { updateGate.Release(); }
        }
        if (enabled) await Task.Run(() => StartMaintenanceAsync(ct), ct);
        }
        finally { supportGate.Release(); }
    }
    public void EnablePrivateNetwork()
    {
        Exception? promotionFailure = null;
        lock (transportLock)
        {
            ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
            if (Volatile.Read(ref started) == 0) throw new InvalidOperationException("Start the agent before enabling its private-network listener.");
            if (privateNetworkEnabled)
            {
                if (Volatile.Read(ref listening) == 0) throw new InvalidOperationException("The private-network listener is not accepting connections.");
                return;
            }

            Volatile.Write(ref listening, 0);
            try { NetworkListener.Stop(); } catch (SocketException) { }
            try { discovery?.Dispose(); } catch { }

            try
            {
                (listener, discovery) = CreateStartedTransport(IPAddress.Any);
                privateNetworkEnabled = true;
                StartTransportLoopsLocked();
            }
            catch (SocketException ex)
            {
                promotionFailure = ex;
                try
                {
                    (listener, discovery) = CreateStartedTransport(IPAddress.Loopback);
                    privateNetworkEnabled = false;
                    StartTransportLoopsLocked();
                }
                catch (SocketException restoreFailure)
                {
                    throw new IOException("The private-network listener failed and loopback pairing could not be restored.",
                        new AggregateException(ex, restoreFailure));
                }
            }
        }

        if (promotionFailure != null)
        {
            Status?.Invoke("Private-network listening failed; loopback pairing remains available with the same code.");
            throw new IOException("The private-network listener could not start; loopback pairing was restored.", promotionFailure);
        }
        Status?.Invoke("Private-network listening is active; the current pairing code remains valid.");
    }
    private (TcpListener Listener, UdpClient Discovery) CreateStartedTransport(IPAddress address)
    {
        var nextListener = new TcpListener(address, Port);
        UdpClient? nextDiscovery = null;
        try
        {
            nextDiscovery = new UdpClient(new IPEndPoint(address, Discovery.Port));
            nextListener.Start();
            return (nextListener, nextDiscovery);
        }
        catch
        {
            try { nextListener.Stop(); } catch { }
            try { nextDiscovery?.Dispose(); } catch { }
            throw;
        }
    }
    private void StartTransportLoopsLocked()
    {
        TcpListener activeListener = NetworkListener;
        UdpClient activeDiscovery = discovery!;
        long generation = ++transportGeneration;
        Volatile.Write(ref listening, 1);
        _ = Task.Run(() => AcceptAsync(activeListener, generation));
        _ = Task.Run(() => DiscoverAsync(activeDiscovery));
    }
    public (string Ticket, DateTimeOffset ExpiresUtc) PrepareUpdateReconnect(string replacementHash, DateTimeOffset deadline)
    {
        lock (authLock)
        {
            if (!SupportEnabled || tokenHash.Length == 0 || !Safety.Equal(controllerBinaryHash, replacementHash))
                throw new UnauthorizedAccessException("Only the authenticated controller binary can replace the agent.");
            return resumeStore.Create(tokenHash, controllerBinaryHash, ExecutableIdentity.Sha256, replacementHash, deadline, updateOnly, controllerFingerprint);
        }
    }
    private async Task WatchSessionAsync()
    {
        var permission = new UpdateAdminStore(securityRoot);
        try
        {
            while (!stop.IsCancellationRequested)
            {
                await Task.Delay(500, stop.Token); _ = Pairing.CurrentCode;
                if (Internet != null && !UnattendedSupport.IsWorker)
                {
                    bool enabled = AutomaticWan.Enabled(securityRoot);
#if RD_NATIVE_DESKTOP
                    var wan = session.Wan(automaticWan.Active, enabled);
                    if (wan.Configure) Internet.SetAutomaticWan(enabled);
                    if (wan.Stop) _ = automaticWan.Stop();
#else
                    if (!Session.HasPaired) Internet.SetAutomaticWan(enabled);
                    if (automaticWan.Active && (!Session.Connected || !enabled)) _ = automaticWan.Stop();
#endif
                }
                if (permission.RoleRefreshDue(Environment.TickCount64, Paired))
                {
                    bool allowed = !permission.IsAdmin || AdminMaintenancePreference.Load(securityRoot);
                    if (allowed != observedSupportPermission)
                    {
                        observedSupportPermission = allowed;
                        try { await SetSupportEnabledAsync(null, stop.Token); }
                        catch (Exception ex) when (!stop.IsCancellationRequested) { Status?.Invoke("Support permission cleanup failed: " + ex.Message); }
                    }
                }
#if RD_NATIVE_DESKTOP
                var action = session.Check(UnattendedSupport.IsWorker && UnattendedSupport.DesktopPending,
                    desktopTransport?.ServiceOwned != true && UnattendedSupport.ScreenOnly, updateOnly && updates.PendingExitPlan == null);
                if (action == NativeReceiverSession.ActionRequired.None) continue;
                if (action == NativeReceiverSession.ActionRequired.ReleaseUpdate) { ReleaseUpdateSession(); continue; }
                if (action == NativeReceiverSession.ActionRequired.Terminate)
                {
#else
                if (UnattendedSupport.IsWorker && UnattendedSupport.DesktopPending) continue;
                if (session.ShouldExit || desktopTransport?.ServiceOwned != true && UnattendedSupport.ScreenOnly && Session.HasPaired && !Session.Connected)
                {
                    if (updateOnly && updates.PendingExitPlan == null) { ReleaseUpdateSession(); continue; }
#endif
                    try { await TerminateAsync(); return; }
                    catch (Exception ex) when (!stop.IsCancellationRequested)
                    {
                        Status?.Invoke("Session ended; retrying update cleanup: " + ex.Message);
                        await Task.Delay(TimeSpan.FromSeconds(5), stop.Token);
                    }
                }
                if (!Session.Connected && Session.HasPaired) { Native.ReleaseAllInput(); Operations.Clipboard?.Pause(); }
            }
        }
        catch (OperationCanceledException) { }
    }
    public async Task TerminateAsync(CancellationToken ct = default, SupportSessionSnapshot? expected = null, bool explicitEnd = false)
    {
        if (Volatile.Read(ref disposed) != 0) return;
        lock (authLock)
        {
            int prior = Interlocked.CompareExchange(ref terminating, 1, 0);
            if (prior == 2) return;
            if (!session.TryEnd(expected))
            {
                if (prior == 0) Interlocked.CompareExchange(ref terminating, 0, 1);
                throw new RemoteOperationException("session_changed", "Check local_status again.");
            }
        }
        Native.ReleaseAllInput();
        foreach (var job in running.Values) job.Cancel();
        await updateGate.WaitAsync(ct);
        try
        {
            if (Volatile.Read(ref disposed) != 0) return;
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
            deadline.CancelAfter(TimeSpan.FromSeconds(35));
            await updates.CancelActiveAsync(deadline.Token);
            await CancelPlannedPowerAsync(deadline.Token);
            // Retain the listener in an unauthorized idle state so the
            // controller can distinguish termination from a temporary outage.
            Revoke();
            if (desktopTransport != null && !UnattendedSupport.IsWorker)
                await UnattendedSupport.ReleaseDesktopAsync(deadline.Token, end: explicitEnd);
            Volatile.Write(ref terminating, 2); TerminationRequested?.Invoke(AgentStopReason.SupportEnded);
        }
        finally { updateGate.Release(); }
    }
    private void ClearActiveGrant()
    {
        lock (authLock) { tokenHash = ""; controllerBinaryHash = ""; controllerMobileKey = null; BindController(null); grantLifetime.Cancel(); grantLifetime = new(); Pairing.Close(); }
        foreach (var job in running.Values) job.Cancel();
        Native.ReleaseAllInput();
        Operations.Maintenance.End(); requests.Clear();
        Operations.Clipboard?.Pause();
    }
    public void Revoke()
    {
        ClearActiveGrant();
        resumeStore.Clear(); resumed = null; resumeAccepted = false;
        restartStore.Clear(); restartAuthorization = null;
        Vault.Save(authPath, []);
        Status?.Invoke("Access revoked. Active operations cancelled.");
    }
    private async Task AcceptAsync(TcpListener activeListener, long generation)
    {
        try
        {
            while (!stop.IsCancellationRequested)
            {
                var tcp = await activeListener.AcceptTcpClientAsync(stop.Token);
#if RD_NATIVE_DESKTOP
                bool remoteAllowed = privateNetworkEnabled || IsLocalPeer(tcp.RemoteEndPoint.Address);
#else
                bool remoteAllowed = privateNetworkEnabled || tcp.Client.RemoteEndPoint is IPEndPoint remote && IsLocalPeer(remote.Address);
#endif
                if (!remoteAllowed || !slots.Wait(0)) { tcp.Dispose(); continue; }
#if !RD_NATIVE_DESKTOP
                tcp.NoDelay = true;
#endif
                _ = ServeAsync(tcp);
            }
        }
        catch (Exception ex) when (ex is OperationCanceledException or ObjectDisposedException or SocketException) { }
        finally
        {
            lock (transportLock)
            {
                if (Volatile.Read(ref disposed) == 0 && generation == transportGeneration && ReferenceEquals(listener, activeListener))
                    Volatile.Write(ref listening, 0);
            }
        }
    }
    private static bool IsLocalPeer(IPAddress peer)
    {
        if (IPAddress.IsLoopback(peer)) return true;
        if (peer.AddressFamily != AddressFamily.InterNetwork) return false;
#if RD_NATIVE_DESKTOP
        return NativeNetwork.IsLanAddress(peer);
#else
        var addresses = NetworkInterface.GetAllNetworkInterfaces().Where(n => n.OperationalStatus == OperationalStatus.Up)
            .SelectMany(n => n.GetIPProperties().UnicastAddresses).Where(a => a.Address.AddressFamily == AddressFamily.InterNetwork);
        byte[] remote = peer.GetAddressBytes();
        return addresses.Any(a => a.Address.GetAddressBytes().Zip(a.IPv4Mask.GetAddressBytes(), (ip, mask) => (byte)(ip & mask)).SequenceEqual(remote.Zip(a.IPv4Mask.GetAddressBytes(), (ip, mask) => (byte)(ip & mask))));
#endif
    }
    private IReadOnlyList<DirectEndpoint> DirectEndpoints()
    {
        if (!privateNetworkEnabled) return [];
        var hosts = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        void Add(string value)
        {
            if (IPAddress.TryParse(value, out var address) && address.AddressFamily == AddressFamily.InterNetwork && !IPAddress.IsLoopback(address))
                hosts.Add(address.ToString());
        }
#if RD_NATIVE_DESKTOP
        foreach (var address in NativeUdp.LocalAddresses()) Add(address);
#else
        foreach (var nic in NetworkInterface.GetAllNetworkInterfaces().Where(x => x.OperationalStatus == OperationalStatus.Up))
            foreach (var address in nic.GetIPProperties().UnicastAddresses.Where(x => x.Address.AddressFamily == AddressFamily.InterNetwork))
                Add(address.Address.ToString());
#endif
        if (Internet?.PublicIp is { Length: > 0 } publicIp) Add(publicIp);
        return hosts.Select(host => new DirectEndpoint(host, Port)).ToArray();
    }
    private async Task ServeAsync(TcpClient tcp)
    {
#if RD_NATIVE_DESKTOP
        var source = tcp.RemoteEndPoint.Address;
#else
        var source = (tcp.Client.RemoteEndPoint as IPEndPoint)?.Address;
#endif
        if (await PhoneWan.TryAcceptAsync(tcp, source, stop.Token)) { slots.Release(); return; }
        using (tcp) await ServeAsync(tcp.GetStream(), directSource: source);
    }
    private async Task AcceptInternetAsync(Stream transport)
    {
        if (Volatile.Read(ref disposed) != 0 || !slots.Wait(0)) return;
        await ServeAsync(transport);
    }
    private async Task ServeAsync(Stream transport, bool localDesktop = false, IPAddress? directSource = null, CancellationToken desktopLifetime = default)
    {
        Task<DirectEndpoint?> RequestedWanAsync(Request request, CancellationToken grant)
        {
            if (!UnattendedSupport.IsPresence && privateNetworkEnabled && IsListening && Port == 45832 && !updateOnly && SupportEnabled &&
                transport is WebSocketStream channel && Internet is { } internet && Session.Connected &&
                request.Args.TryGetProperty("automaticWan", out var requested) && requested.ValueKind == JsonValueKind.True &&
                AutomaticWan.Enabled(securityRoot))
                return automaticWan.RequestAsync(channel.ControllerIp, internet.PublicIp, grant, stop.Token);
            return Task.FromResult<DirectEndpoint?>(null);
        }

        CancellationToken permission;
        bool allowedAtAccept;
        lock (authLock) { allowedAtAccept = SupportEnabled; permission = allowedAtAccept ? supportLifetime.Token : CancellationToken.None; }
        Request? inputOpen = null;
        CancellationTokenRegistration persistentInputGrant = default;
        CancellationTokenRegistration inputDesktop = default;
        Request? updateOpen = null;
        CancellationTokenRegistration persistentUpdateGrant = default;
        var flow = new ReceiverConnection();
        CancellationTokenRegistration heartbeatGrant = default;
        CancellationTokenRegistration commandGrant = default;
        MobileController? mobile = null;
#if RD_NATIVE_DESKTOP
        using (var encrypted = localDesktop ? null : new NativeTlsStream(transport, true, peer =>
#else
        using (var encrypted = localDesktop ? null : new SslStream(transport, true, (_, peer, _, _) =>
#endif
        {
            if (UpdateAdminStore.IsControllerCertificate(peer)) return true;
            mobile = privateProfile == null ? null : MobileController.FromCertificate(peer, DateTimeOffset.UtcNow, privateProfile.GroupId);
            return mobile != null;
        }))
        using (var timeout = CancellationTokenSource.CreateLinkedTokenSource(stop.Token, permission, desktopLifetime))
        {
            timeout.CancelAfter(TimeSpan.FromMinutes(6));
            try
            {
                using var handshake = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token); handshake.CancelAfter(10000);
                // Automatic login can precede the signed-out worker. In that case
                // the registered app owns TLS and validates its own restart ticket.
                // Forward encrypted bytes only for this exact, unlocked login.
                if (nativeReceiver && UnattendedSupport.IsPresence && serviceDesktop is
                    { State.Mode: ReceiverMode.Registered, State.Transport: { PendingRestartBinding: not null } target } owner)
                {
                    if (Paired || !owner.Available || !allowedAtAccept ||
                        !InteractiveProcessLauncher.IsConsoleUnlocked(owner.State.SessionId, target.DesktopProcess.UserSid)) return;
                    using var changed = owner.Stop.Token.Register(timeout.Cancel);
                    await using var pipe = await OpenDesktopAsync(target, handshake.Token);
                    timeout.CancelAfter(TimeSpan.FromHours(12));
                    await RelayDesktopAsync(transport, pipe, timeout.Token);
                    return;
                }
                if (encrypted != null)
#if RD_NATIVE_DESKTOP
                    await encrypted.AuthenticateAsync(certificate, true, handshake.Token);
#else
                    await encrypted.AuthenticateAsServerAsync(new SslServerAuthenticationOptions {
                        ServerCertificate = certificate, EnabledSslProtocols = SslProtocols.Tls12 | SslProtocols.Tls13,
                        ClientCertificateRequired = true, AllowRenegotiation = false
                    }, handshake.Token);
#endif
                var tls = (Stream?)encrypted ?? transport;
                using var expiry = new CancellationTokenSource();
                using var expiryLink = expiry.Token.Register(timeout.Cancel);
                if (mobile != null)
                {
                    double remaining = mobile.ExpiresUnix - DateTimeOffset.UtcNow.ToUnixTimeSeconds();
                    expiry.CancelAfter(TimeSpan.FromSeconds(Math.Clamp(remaining, 0, 86400)));
                }
                if (transport is WebSocketStream relay) relay.EnableWriteBuffering();
                var r = await Wire.ReadAsync<Request>(tls, handshake.Token);
                while (true)
                {
                    var op = Classify(r.Operation);
                    var binding = serviceDesktop;
                    string? mobileKey = IsServiceDesktop ? controllerMobileKey : mobile?.PublicKey;
                    if (RejectRequest(r, op, binding, localDesktop && !desktopLifetime.IsCancellationRequested,
                        allowedAtAccept && SupportEnabled, mobileKey != null) is { } rejection)
                    {
                        await Wire.WriteAsync(tls, rejection, timeout.Token);
                        return;
                    }
                    if (privateProfile != null && !await PermitPrivateRequestAsync(r.Operation, mobileKey != null, timeout.Token))
                    {
                        await Wire.WriteAsync(tls, Reply.Failure(r.Id, "access_denied", "Private access could not be confirmed."), timeout.Token);
                        return;
                    }
                    if (UnattendedSupport.IsWorker && UnattendedSupport.DesktopPending &&
                        (UnattendedSupport.Desktop != null || r.Operation is not ("power.cancelWait" or "session.heartbeat" or "screen.refresh")))
                    {
                        // The next complete request is still on the same outer
                        // channel. Reopen ordered input/update only on the pipe.
                        timeout.CancelAfter(TimeSpan.FromHours(12));
                        if (flow.Heartbeat && op.Action == Handler.Heartbeat)
                            r = r with { Args = Json.Element(new { keepAlive = true }) };
                        await ForwardDesktopAsync(tls, r, inputOpen ?? updateOpen, timeout.Token);
                        return;
                    }
                    Reply reply;
                    if (UpdateAdminProof.IsAdminRequest(r.Operation))
                    {
                        handshake.CancelAfter(TimeSpan.FromSeconds(30));
                        await ServeAdminAsync(tls, r, handshake.Token);
                        return;
                    }
                    if (r.Operation == "pair.v2")
                    {
                        string expected = r.Args.Str("consoleChangeId");
                        bool cold = nativeReceiver && binding is { CurrentConsole: true, State.Mode: ReceiverMode.Registered, State.Transport: null };
                        bool StillCurrent(bool preparing = false) => binding == serviceDesktop &&
                            (binding == null || binding.Available || preparing && cold) &&
                            (expected.Length == 0 || mobile == null && privateProfile != null && UnattendedSupport.ConsoleChange?.Id == expected);
                        if (!StillCurrent(preparing: true))
                        {
                            await Wire.WriteAsync(tls, Reply.Failure(r.Id, "session_changed", "Windows changed sessions again."), timeout.Token);
                            return;
                        }
                        if (Session.HasPaired && !updateOnly)
                        {
                            await Wire.WriteAsync(tls, Reply.Failure(r.Id, "session_busy", "The device is already in use."), timeout.Token);
                            return;
                        }
                        if (Volatile.Read(ref terminating) != 0 || Volatile.Read(ref disposed) != 0)
                            throw new AuthenticationException("This support session has ended.");
                        if (!await pairingSlot.WaitAsync(0, handshake.Token)) throw new AuthenticationException("Another pairing attempt is in progress.");
                        try
                        {
                            handshake.CancelAfter(TimeSpan.FromSeconds(30));
                            CancellationToken pairedGrant = default;
                            string? ticket = privateProfile == null ? null : r.Args.Str("ticket");
                            string? controller = ticket == null ? null :
                                await AcceptControllerAsync(ticket, mobile?.PublicKey, handshake.Token);
                            async Task<bool> PrepareAsync(CancellationToken ct)
                            {
                                var prepared = await PrepareRegisteredDesktopAsync(binding!.State, ct);
                                if (prepared != null)
                                {
                                    binding = prepared;
                                    if (StillCurrent()) return true;
                                }
                                await Wire.WriteAsync(tls, Reply.Failure(r.Id, "session_changed", "The Windows desktop is not available."), ct);
                                throw new AuthenticationException("The registered desktop did not attach.");
                            }
                            await PairingTransport.AcceptAsync(tls, r, Pairing, Fingerprint, (token, controllerHash) =>
                            {
                                lock (authLock)
                                {
                                    if (!StillCurrent() || !SupportEnabled || Volatile.Read(ref terminating) != 0)
                                        throw new AuthenticationException("Receiving support is disabled on this device.");
                                    if (Session.HasPaired && !updateOnly) throw new AuthenticationException("The device is already in use.");
                                    tokenHash = Safety.Hash(token); controllerBinaryHash = controllerHash; grantLifetime.Cancel(); grantLifetime = new();
                                    controllerMobileKey = mobile?.PublicKey;
                                    BindController(controller);
                                    updateOnly = false;
                                    updates.ResetControllerSynchronization();
                                    foreach (var job in running.Values) job.Cancel(); requests.Clear();
                                    session.Pair(mobile == null && Safety.Equal(controllerBinaryHash, ExecutableIdentity.Sha256), mobileController: mobile != null);
                                    pairedGrant = grantLifetime.Token;
                                    if (binding != null)
                                    {
                                        initialDesktop = binding.State.Generation;
                                        StartServiceDesktop(binding);
                                    }
                                }
                            }, handshake.Token, ticket, cold ? PrepareAsync : UnattendedSupport.IsPresence && (binding == null || binding.State.Mode == ReceiverMode.Presence)
                                ? ct => RequestShareAsync(controller, mobile?.PublicKey, ct, binding) : null);
                            // Prepare the same scoped lease while the phone opens its viewer. Pairing never waits for the router.
                            if (mobile != null) _ = RequestedWanAsync(r, pairedGrant);
                            if (UnattendedSupport.IsWorker) await UnattendedSupport.PublishHandoffAsync(this, handshake.Token);
                            _ = Task.Run(() => StartMaintenanceAsync()); Status?.Invoke(mobile == null
                                ? "Controller paired." : "Phone controller paired.");
                        }
                        finally
                        {
                            if (UnattendedSupport.IsPresence && consentedDesktop != null && !Paired)
                                await TerminateAsync();
                            pairingSlot.Release();
                        }
                        return;
                    }
                    else
                    {
                        bool authorized; CancellationToken grant;
#if RD_NATIVE_DESKTOP
                        NativeIdentity.Grant decision;
                        lock (authLock)
                        {
                            grant = grantLifetime.Token;
                            decision = NativeIdentity.Evaluate(r, tokenHash, controllerBinaryHash, SupportEnabled,
                                !grant.IsCancellationRequested && Volatile.Read(ref terminating) == 0,
                                controllerMobileKey == mobileKey, updateOnly, mobileKey != null, IsServiceDesktop, binding != null);
                        }
                        authorized = decision is NativeIdentity.Grant.Allow or NativeIdentity.Grant.Rebind;
                        if (decision is NativeIdentity.Grant.Rebind or NativeIdentity.Grant.WrongBuild)
                        {
                            if (decision == NativeIdentity.Grant.WrongBuild)
#else
                        lock (authLock)
                        {
                            authorized = SupportEnabled && tokenHash.Length != 0 && Safety.Equal(tokenHash, Safety.Hash(r.Token ?? "")) &&
                                controllerMobileKey == mobileKey;
                            grant = grantLifetime.Token;
                        }
                        if (authorized && !PairingExchange.ValidHash(r.BinarySha256)) authorized = false;
                        if (authorized && Volatile.Read(ref terminating) != 0) authorized = false;
                        if (authorized && !Safety.Equal(controllerBinaryHash, r.BinarySha256!.ToUpperInvariant()))
                        {
                            if (updateOnly || mobileKey != null || IsServiceDesktop || binding != null)
#endif
                            { await Wire.WriteAsync(tls, Reply.Failure(r.Id, "access_denied", "Authorization is bound to the paired controller build."), timeout.Token); return; }
                            await updateGate.WaitAsync(timeout.Token);
                            try
                            {
                                if (Volatile.Read(ref terminating) != 0 || updates.PendingExitPlan != null) authorized = false;
                                else
                                {
                                    lock (authLock)
                                    {
                                        if (grant.IsCancellationRequested || grant != grantLifetime.Token) return;
                                        controllerBinaryHash = r.BinarySha256!.ToUpperInvariant();
                                        updates.ResetControllerSynchronization();
                                        session.SetBinaryMatched(Safety.Equal(controllerBinaryHash, ExecutableIdentity.Sha256));
                                    }
                                    Native.ReleaseAllInput();
                                    foreach (var job in running.Values) job.Cancel();
                                }
                            }
                            finally { updateGate.Release(); }
                        }
                        bool resumePending = (resumed != null || restartAuthorization != null) && !Volatile.Read(ref resumeAccepted);
                        if (flow.Bind(ChannelRole.Command, authorized && r.KeepAlive, timeout))
                            commandGrant = grant.Register(timeout.Cancel);
                        bool lockRequested = RequestsScreenLock(r);
                        var tools = authorized && !updateOnly && !resumePending &&
                            (op.Action == Handler.Heartbeat || op.Has(Scope.User))
                            ? SharedTools(binding, mobileKey) : null;
                        bool CanLockScreen() => !updateOnly && !resumePending && Session.Ready &&
                            (!UnattendedSupport.IsWorker && Environment.UserInteractive || binding is { Ready: true, State.Mode: ReceiverMode.Registered });
                        if (resumePending && (resumed?.ExpiresUtc ?? restartAuthorization!.ExpiresUtc) <= DateTimeOffset.UtcNow) { session.End(); authorized = false; }
                        if (authorized && !grant.IsCancellationRequested && !resumePending && r.Operation != "session.disconnect")
                        {
                            session.Observe();
                            if (directSource != null) automaticWan.ObserveDirect(directSource);
                        }
                        var route = SelectRoute(r, op, binding, mobileKey != null, authorized && !grant.IsCancellationRequested, resumePending, tools != null);
                        if (route == Route.Deny) reply = Reply.Failure(r.Id, "access_denied", "This support session is not authorized or has ended.");
                        else if (route == Route.Shutdown)
                        {
                            reply = op.Action == Handler.Heartbeat ? Reply.Success(r.Id, new { shuttingDown = true })
                                : Reply.Failure(r.Id, "device_shutting_down", "Windows is shutting down.");
                            await Wire.WriteAsync(tls, reply, timeout.Token);
                            streamSender.ShutdownSent.TrySetResult();
                            return;
                        }
                        else if (route == Route.UpdateOnly)
                            reply = Reply.Failure(r.Id, "update_only", "This grant permits software updates only.");
                        else if (route == Route.Release)
                        {
                            await updateGate.WaitAsync(timeout.Token);
                            try
                            {
                                await updates.CancelActiveAsync(timeout.Token);
                                await Wire.WriteAsync(tls, Reply.Success(r.Id, new { released = true }), timeout.Token);
                                ReleaseUpdateSession(); return;
                            }
                            finally { updateGate.Release(); }
                        }
                        else if (route == Route.Resume)
                            reply = Reply.Failure(r.Id, "resume_required", "Present the bounded reconnect ticket before resuming support.");
                        else if (route == Route.SignIn)
                            reply = Reply.Failure(r.Id, "sign_in_pending", "Waiting for the unlocked Windows desktop.");
                        else if (route == Route.Switching)
                            reply = r.Operation switch
                            {
                                "screen.refresh" => Reply.Success(r.Id, new { requested = false }),
                                "status" => Reply.Success(r.Id, new { machine = Environment.MachineName, screenShareOnly = true, desktopReady = false }),
                                _ => Reply.Failure(r.Id, op.Action == Handler.Stream ? "stream_failed" : "session_changed", "Windows is switching desktops.")
                            };
                        else if (route == Route.UserTools && tools != null && binding != null)
                        {
                            // Never dispatch user commands in the service process, even on a pipe failure.
                            using var share = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token, grant, binding.Stop.Token);
                            await using var pipe = await OpenShareAsync(r, share.Token, tools);
                            if (op.Action == Handler.Transfer)
                            {
                                timeout.CancelAfter(TimeSpan.FromHours(12));
                                await RelayDesktopAsync(tls, pipe, share.Token);
                                return;
                            }
                            reply = await Wire.ReadAsync<Reply>(pipe, share.Token);
                        }
                        else if (route == Route.ScreenOnly)
                            reply = Reply.Failure(r.Id, "screen_share_only", "Only screen sharing is available with this Windows user.");
                        else if (route == Route.Follow && binding != null)
                        {
                            using var screen = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token, grant);
                            timeout.CancelAfter(TimeSpan.FromHours(12));
                            if (r.Args.TryGetProperty("serviceVideo", out var video) && video.ValueKind == JsonValueKind.True)
                            {
                                await StreamConsoleAsync(tls, r, screen.Token);
                                return;
                            }
                            if (!await StreamServiceDesktopAsync(tls, r, binding, screen.Token)) return;
                            // Reauthorize the next screen request, including the new desktop generation.
                            timeout.CancelAfter(TimeSpan.FromMinutes(2));
                            r = await Wire.ReadAsync<Request>(tls, screen.Token);
                            if (r.Operation != "screen.stream" || r.DesktopGeneration <= 0) return;
                            continue;
                        }
                        else if (route == Route.Desktop && binding != null)
                        {
                            timeout.CancelAfter(TimeSpan.FromHours(12));
                            await ForwardServiceDesktopAsync(tls, r, binding, grant, timeout.Token);
                            return;
                        }
                        else if (route != Route.Local)
                            throw new UnauthorizedAccessException("No valid receiver route.");
                        else if (lockRequested && (!CanLockScreen() || !(binding == null ? await Native.TryLockScreenAsync(timeout.Token)
                            : await LockServiceDesktopAsync(r, binding, grant, timeout.Token))))
                            reply = Reply.Failure(r.Id, "lock_failed", "Windows could not confirm the screen was locked. The session remains open.");
                        else if (op.Action == Handler.Lock)
                            reply = Reply.Success(r.Id, new { lockRequested });
                        else if (UnattendedSupport.IsPresence && op.Has(Scope.Desktop))
                        {
                            using var share = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token, grant, binding?.Stop.Token ?? default);
                            if (op.Action == Handler.Stream)
                            {
                                timeout.CancelAfter(TimeSpan.FromHours(1));
                                await StreamSharedDesktopAsync(tls, r, share.Token);
                                return;
                            }
                            reply = await CallSharedDesktopAsync(r, share.Token);
                        }
                        else if (op.Action == Handler.Maintenance)
                            reply = Reply.Success(r.Id, SessionMaintenanceStatus());
                        else if (UnattendedSupport.ScreenOnly && op.Action == Handler.Status)
                            reply = Reply.Success(r.Id, new { machine = Environment.MachineName, screenShareOnly = true, elevated = false,
                                signedOut = UnattendedSupport.IsLockScreenOnly, display = IsServiceDesktop ? DesktopCapture.State() : null,
                                clock = UnattendedSupport.IsLockScreenOnly ? SignedOutDesktop.ClockState : null });
                        else if (op.Action == Handler.Refresh)
                        {
                            WakeCapture(); reply = Reply.Success(r.Id, new { requested = true });
                        }
                        else if (op.Action == Handler.Heartbeat)
                        {
                            if (flow.Bind(ChannelRole.Heartbeat, !flow.Heartbeat && r.Args.TryGetProperty("keepAlive", out var keepAlive)
                                && keepAlive.ValueKind == JsonValueKind.True, timeout))
                                heartbeatGrant = grant.Register(timeout.Cancel);
                            session.Observe();
                            var capabilities = HeartbeatCapabilities(binding, mobileKey != null, tools != null);
                            reply = flow.Heartbeat && r.Args.TryGetProperty("interactive", out var quick) && quick.ValueKind == JsonValueKind.True
                                ? Reply.Success(r.Id, new { ready = true })
                                : Reply.Success(r.Id, new { machine = Environment.MachineName, session = Session, persistent = flow.Heartbeat,
                                    desktopGeneration = binding?.State.Generation ?? 0, desktopReady = binding?.Ready ?? true, signedOut = binding?.SignIn ?? UnattendedSupport.IsWorker,
                                    followDesktop = capabilities.Follow, screenShareOnly = capabilities.ScreenOnly,
                                    // 0.9.91 controllers need this flag to select the user command path.
                                    userCommands = capabilities.Commands, clipboardAvailable = capabilities.Clipboard,
                                    console = mobile == null ? ConsolePosition() : null, canLockScreen = CanLockScreen(), agentBinarySha256 = ExecutableIdentity.Sha256, controllerBinarySha256 = controllerBinaryHash, binaryMatched = Session.BinaryMatched, processId = Environment.ProcessId, maintenance = await HeartbeatMaintenanceAsync(timeout.Token) });
                        }
                        else if (op.Action == Handler.Disconnect)
                        {
                            Native.ReleaseAllInput(); Operations.Clipboard?.Pause(); session.Disconnect();
                            _ = automaticWan.Stop();
                            reply = Reply.Success(r.Id, new { session = Session, lockRequested });
                        }
                        else if (op.Action == Handler.Resume)
                        {
                            if (resumed == null || resumed.ExpiresUtc <= DateTimeOffset.UtcNow ||
                                !Safety.Equal(resumed.TicketHash, Safety.Hash(r.Args.Str("ticket"))))
                                reply = Reply.Failure(r.Id, "resume_denied", "Update reconnect authorization is invalid or expired.");
                            else
                            {
                                Volatile.Write(ref resumeAccepted, true); session.Observe();
                                reply = Reply.Success(r.Id, new { resumed = true, agentBinarySha256 = ExecutableIdentity.Sha256, binaryMatched = Session.BinaryMatched });
                            }
                        }
                        else if (op.Action == Handler.End)
                        {
                            // Keep this socket alive until the controller knows whether
                            // an armed replacement was safely cancelled.
                            if (Interlocked.CompareExchange(ref terminating, 1, 0) == 2) return;
                            session.End(); Native.ReleaseAllInput();
                            foreach (var job in running.Values) job.Cancel();
                            await updateGate.WaitAsync(timeout.Token);
                            try
                            {
                                using var endDeadline = new CancellationTokenSource(TimeSpan.FromSeconds(35));
                                await updates.CancelActiveAsync(endDeadline.Token);
                                await CancelPlannedPowerAsync(endDeadline.Token);
                                await Wire.WriteAsync(tls, Reply.Success(r.Id, new { ended = true, lockRequested }), timeout.Token);
                                Revoke(); Volatile.Write(ref terminating, 2); TerminationRequested?.Invoke(AgentStopReason.SupportEnded);
                            }
                            finally { updateGate.Release(); }
                            return;
                        }
                        else if (op.Action == Handler.UpdateOpen && !Guid.TryParse(r.Id, out _))
                            reply = Reply.Failure(r.Id, "invalid_id", "Request id must be a UUID.");
                        else if (op.Action == Handler.UpdateOpen)
                        {
                            // The controller keeps this authenticated stream open
                            // for the ordered update transfer. Tie its lifetime to
                            // the support grant and extend the normal short RPC
                            // timeout while chunks are being acknowledged.
                            if (flow.Bind(ChannelRole.Update, true, timeout))
                            {
                                updateOpen = r;
                                persistentUpdateGrant = grant.Register(timeout.Cancel);
                            }
                            reply = Reply.Success(r.Id, new { ready = true, binaryChunks = true });
                        }
                        else if (op.Action == Handler.UpdateTransfer)
                        {
                            await updateGate.WaitAsync(timeout.Token);
                            try
                            {
                                timeout.CancelAfter(TimeSpan.FromHours(12));
                                using var transferGrant = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token, grant);
                                running[r.Id] = transferGrant;
                                try { await updates.ReceiveAsync(tls, r, session.Observe, transferGrant.Token); }
                                finally { running.TryRemove(r.Id, out _); }
                            }
                            finally { updateGate.Release(); }
                            return;
                        }
                        else if (updates.IsOperation(r.Operation))
                        {
                            await updateGate.WaitAsync(timeout.Token);
                            try
                            {
                                if (Volatile.Read(ref terminating) != 0) reply = Reply.Failure(r.Id, "session_ended", "The support session is ending.");
                                else
                                {
                                    using var updateDeadline = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token, grant);
                                    int maximumSeconds = r.Operation == "update.stage" ? SupportOperationTimeouts.UpdateStageSeconds : 120;
                                    updateDeadline.CancelAfter(TimeSpan.FromSeconds(Math.Clamp(r.TimeoutSeconds, 1, maximumSeconds)));
                                    byte[] binaryChunk = [];
                                    if (r.Operation == "update.chunk.binary")
                                    {
                                        int count = r.Args.Int("count");
                                        if (count is < 1 or > 512 * 1024) throw new InvalidDataException("Invalid update chunk length.");
                                        binaryChunk = new byte[count];
                                        await tls.ReadExactlyAsync(binaryChunk, updateDeadline.Token);
                                    }
                                    reply = await updates.DispatchAsync(r, updateDeadline.Token, binaryChunk);
                                    if (r.Operation == "update.confirm" && reply.Ok)
                                    {
                                        session.SetBinaryMatched(Safety.Equal(controllerBinaryHash, ExecutableIdentity.Sha256));
                                        if (Session.BinaryMatched) { resumeStore.Clear(); resumed = null; }
                                    }
                                    if (r.Operation == "update.cancel" && reply.Ok) { resumeStore.Clear(); resumed = null; }
                                }
                                try
                                {
                                    await Wire.WriteAsync(tls, reply with { KeepAlive = flow.Next(reply.Ok, false, updateReply: true).Keep }, timeout.Token);
                                }
                                catch when (r.Operation == "update.commit" && reply.Ok)
                                {
                                    resumeStore.Clear(); resumed = null; resumeAccepted = false;
                                    using var abortDeadline = new CancellationTokenSource(TimeSpan.FromSeconds(35));
                                    try { await updates.CancelActiveAsync(abortDeadline.Token); }
                                    catch (Exception ex)
                                    {
                                        Interlocked.CompareExchange(ref terminating, 1, 0); session.End();
                                        Status?.Invoke("Update reply failed; retrying protected cancellation: " + ex.Message);
                                    }
                                    throw;
                                }
                                updates.NotifyReplySent(r, reply);
                            }
                            finally { updateGate.Release(); }
                            if (flow.Next(reply.Ok, false, updateReply: true).Read)
                            { r = await Wire.ReadAsync<Request>(tls, timeout.Token); continue; }
                            return;
                        }
                        else if (op.Action == Handler.Candidates)
                        {
                            var wan = await RequestedWanAsync(r, grant);
                            reply = Reply.Success(r.Id, new { candidates = DirectEndpoints(), wan });
                        }
                        else if (op.Action == Handler.EnsureCurrent && !Session.BinaryMatched)
                            reply = Reply.Failure(r.Id, "binary_mismatch", "Verify the installed agent update before refreshing the support service.");
                        else if (Session.State == "updating" && op.Action is not (Handler.Status or Handler.Maintenance or Handler.Cancel or Handler.EnsureCurrent))
                            reply = Reply.Failure(r.Id, "update_in_progress", "Wait for the current update to finish before starting support.");
                        else if (op.Action == Handler.Power)
                        {
                            using var powerLifetime = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token, grant);
                            reply = await HandlePowerAsync(r, powerLifetime.Token);
                        }
                        else if (op.Action == Handler.InputOpen && !Guid.TryParse(r.Id, out _))
                            reply = Reply.Failure(r.Id, "invalid_id", "Request id must be a UUID.");
                        else if (op.Action == Handler.InputOpen)
                        {
                            // The controller keeps this authenticated stream open for
                            // ordered mouse/keyboard requests. Tie its lifetime to the
                            // support grant so revocation closes the stream and releases
                            // any native input that may still be held.
                            if (flow.Bind(ChannelRole.Input, true, timeout))
                            {
                                inputOpen = r;
                                persistentInputGrant = grant.Register(timeout.Cancel);
                                if (binding != null) inputDesktop = binding.Stop.Token.Register(timeout.Cancel);
                                // Prime the helper inside the authenticated open. A separate round trip can
                                // time out on cellular and tear down an otherwise healthy input channel.
                                if (!UnattendedSupport.IsPresence && mobile != null && directSource != null && AutomaticWan.IsPublic(directSource))
                                {
                                    var warmup = Json.Element(new { kind = "batch", events = new[] { new { kind = "keepAlive" } } });
                                    await ExecuteAsync(r with { Operation = "ui.input", Args = warmup, TimeoutSeconds = 1 }, grant);
                                    WanLatency.Frame("inputReady", -1, DateTimeOffset.UnixEpoch);
                                }
                            }
                            reply = Reply.Success(r.Id, new { ready = true, inputBatches = true });
                        }
                        else if (op.Action == Handler.Input && r.SignInDesktop && !UnattendedSupport.IsWorker)
                            reply = Reply.Success(r.Id, new { sent = false, applied = false });
                        else if (op.Action == Handler.Transfer)
                        {
                            timeout.CancelAfter(TimeSpan.FromHours(12));
                            using var transferGrant = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token, grant);
                            await Operations.TransferAsync(tls, r, session.Observe, transferGrant.Token);
                            return;
                        }
                        else if (op.Action == Handler.Stream)
                        {
                            bool mobileWan = mobile != null && directSource != null && AutomaticWan.IsPublic(directSource);
                            if (WanLatency.Enabled && transport is WebSocketStream relayStream && Internet is { } internet)
                                WanLatency.Frame("relaySamePublicIp", relayStream.ControllerIp.Length > 0 && relayStream.ControllerIp == internet.PublicIp ? 1 : 0, DateTimeOffset.UnixEpoch);
                            // Long-running viewers acknowledge idle notices even when the desktop is static.
                            bool liveDesktop = mobile == null && r.Args.Str("codec") == "auto" &&
                                r.Args.TryGetProperty("streamIdle", out var notices) && notices.ValueKind == JsonValueKind.True;
                            timeout.CancelAfter(ReceiverConnection.StreamDuration(r.TimeoutSeconds, mobileWan || liveDesktop));
                            using var streamGrant = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token, grant);
                            running[r.Id] = streamGrant;
                            try { await streamSender.StreamAsync(tls, r, streamGrant.Token, mobileWan); }
                            finally { running.TryRemove(r.Id, out _); Native.ReleaseAllInput(); Status?.Invoke("Live screen stream ended."); }
                            return;
                        }
                        else if (op.Action == Handler.Cancel) { if (running.TryGetValue(r.Args.Str("id"), out var job)) job.Cancel(); reply = Reply.Success(r.Id, new { cancellationRequested = true }); }
                        else if (WindowsAdmin.IsInstallationTask(r.Operation) && !CanMaintainInstallation())
                            reply = Reply.Failure(r.Id, "administrator_required", WindowsAdmin.Required);
                        else if (op.Action == Handler.Command && (UnattendedSupport.IsWorker || !DesktopCapture.UserDesktopIsActive))
                            reply = Reply.Failure(r.Id, "session_changed", "The active Windows desktop is unavailable.");
                        else if (op.Action == Handler.Unsupported)
                            reply = Reply.Failure(r.Id, "unsupported", "Use command on the signed-in desktop. Windows controls elevation.");
                        else if (!Guid.TryParse(r.Id, out _)) reply = Reply.Failure(r.Id, "invalid_id", "Request id must be a UUID.");
                        else if (op.Action is Handler.Direct or Handler.Status or Handler.Input) reply = await ExecuteAsync(r, grant);
                        else if (requests.Count >= 2048 && !requests.ContainsKey(r.Id)) reply = Reply.Failure(r.Id, "session_limit", "Restart the agent to clear its 2048-mutation retry cache.");
                        else
                        {
                            string signature = Safety.Hash(r.Operation + r.Args.GetRawText());
                            var entry = requests.GetOrAdd(r.Id, _ => (signature, new Lazy<Task<Reply>>(() => ExecuteAsync(r, grant))));
                            reply = entry.Signature == signature ? await entry.Job.Value : Reply.Failure(r.Id, "id_conflict", "Request id already used with different arguments.");
                        }
                    }
                    var continuation = flow.Next(reply.Ok, op.Action == Handler.Disconnect);
                    await Wire.WriteAsync(tls, reply with { KeepAlive = continuation.Keep }, timeout.Token);
                    if (UnattendedSupport.ScreenOnly && op.Action == Handler.Disconnect && reply.Ok) await TerminateAsync();
                    if (!continuation.Read) return;
                    r = await Wire.ReadAsync<Request>(tls, timeout.Token);
                    if (inputOpen != null && r.Operation == "ui.input") WanLatency.Input("received", r.Args);
                }
            }
            catch (OperationCanceledException) { }
            catch (Exception ex) { Status?.Invoke("TLS/session error: " + ex.GetType().Name + ": " + ex.Message); }
            finally
            {
                persistentInputGrant.Dispose();
                inputDesktop.Dispose();
                persistentUpdateGrant.Dispose();
                heartbeatGrant.Dispose();
                commandGrant.Dispose();
                if (inputOpen != null) Native.ReleaseAllInput();
                slots.Release();
            }
        }
    }
}

// The consenting user process supplies only a stream and has no broker or desktop handoff.
internal sealed partial class DesktopStreamSender(Action? activity = null, Action<string>? status = null,
    Func<bool>? waitingForRestart = null, Func<Stream, Request, StreamAcknowledgements?, CancellationToken, Task>? handoff = null,
    Func<SupportSessionSnapshot>? sessionSnapshot = null, long userDesktopWaitMs = 0)
{
    private readonly Action observe = activity ?? (() => { });
    private bool SignedOut => handoff != null && UnattendedSupport.IsWorker;
    private bool WaitingForRestart => handoff != null && waitingForRestart?.Invoke() == true;
    private long captureEpoch;
    private readonly SemaphoreSlim captureWake = new(0, 1);
    internal void WakeCapture(bool force = true)
    {
        if (force) Interlocked.Increment(ref captureEpoch);
        if (captureWake.CurrentCount == 0) try { captureWake.Release(); } catch (SemaphoreFullException) { }
    }

    internal async Task StreamAsync(Stream tls, Request request, CancellationToken ct, bool mobileWan)
    {
        ct.ThrowIfCancellationRequested();
        if (request.Args.Str("codec") == "auto") { await StreamAdaptiveAsync(tls, request, ct, mobileWan); return; }
        await using var acknowledgements = new StreamAcknowledgements(tls, ct, observe);
        int fps = StreamPolicy.ClampFps(request.Args.Int("fps", StreamPolicy.MaximumFps)); long sequence = 0; string? previousFingerprint = null;
        using var captureBuffer = new CaptureBuffer(allowPrivileged: handoff != null);
        long epoch = Volatile.Read(ref captureEpoch); int unchanged = 0;
        status?.Invoke("Live screen stream active (encrypted). Target " + fps + " fps.");
        try
        {
            while (!ct.IsCancellationRequested)
            {
                if (SignedOut && UnattendedSupport.DesktopPending)
                {
                    await acknowledgements.DrainAsync();
                    await handoff!(tls, request, null, ct);
                    return;
                }
                if (SignedOut && !DesktopCapture.SignInDesktopIsActive)
                {
                    await Task.Delay(100, ct);
                    continue;
                }
                await acknowledgements.ObserveAsync();
                var started = System.Diagnostics.Stopwatch.StartNew();
                long currentEpoch = Volatile.Read(ref captureEpoch);
                if (currentEpoch != epoch) { previousFingerprint = null; epoch = currentEpoch; unchanged = 0; }
                var capture = DesktopCapture.CaptureStream(request.Args.Int("monitor"), request.Args.Int("maxWidth", 1920), request.Args.Int("quality", 65), sequence, previousFingerprint, captureBuffer);
                previousFingerprint = capture.Fingerprint;
                if (capture.Frame is not { } frame)
                {
#if RD_NATIVE_DESKTOP
                    int delay = (int)NativeStream.LegacyDelay(fps, ++unchanged, 0);
#else
                    int delay = Math.Min(1000, 1000 / fps * (1 + ++unchanged / 5));
#endif
                    if (await captureWake.WaitAsync(delay, ct))
                        unchanged = 0;
                    continue;
                }
                unchanged = 0;
                await Wire.WriteAsync(tls, Reply.Success(request.Id, frame), ct);
                await acknowledgements.AddAsync(frame.Sequence);
                sequence++;
#if RD_NATIVE_DESKTOP
                double wait = NativeStream.LegacyDelay(fps, 0, started.Elapsed.TotalMilliseconds);
#else
                double wait = 1000.0 / fps - started.Elapsed.TotalMilliseconds;
#endif
                if (wait > 0) await Task.Delay(TimeSpan.FromMilliseconds(wait), ct);
            }
        }
        catch (Exception ex) when (ex is not (IOException or OperationCanceledException)) { await Wire.WriteAsync(tls, Reply.Failure(request.Id, "stream_failed", ex.Message), ct); }
    }
    // Poll an initially black Winlogon surface at display cadence, including on low-FPS relays.
    internal static TimeSpan? SignInRepaintDelay(bool awaitingPaint, long ageMs, TimeSpan work) =>
        awaitingPaint && ageMs is >= 0 and < 3000
            ? TimeSpan.FromMilliseconds(Math.Max(0, 1000d / StreamPolicy.InteractiveFps - work.TotalMilliseconds))
            : null;

    // A small first JPEG keeps the original virtual coordinates. The next frame is full size,
    // even on a static desktop or if the H.264 encoder cannot start.
    internal static int PreviewWidth(int width, int height, int requested) =>
#if RD_NATIVE_DESKTOP
        NativeStream.Preview(width, height, requested);
#else
        width >= 1600 && width % 2 == 0 && height % 2 == 0 && (requested <= 0 || width / 2 <= requested)
            ? width / 2 : 0;
#endif

    private async Task StreamAdaptiveAsync(Stream tls, Request request, CancellationToken ct, bool mobileWan)
    {
        var pacing = new AdaptiveFrameRate(request.Args.Int("fps", StreamPolicy.MaximumFps));
        int fps = pacing.FramesPerSecond;
        int monitor = request.Args.Int("monitor"); int maxWidth = request.Args.Int("maxWidth", 1920); int quality = request.Args.Int("quality", 65);
        bool controllerCanH264 = !request.Args.TryGetProperty("h264", out var h264Support) || h264Support.ValueKind != JsonValueKind.False;
        bool idleNotices = request.Args.TryGetProperty("streamIdle", out var idle) && idle.ValueKind == JsonValueKind.True;
#if RD_NATIVE_DESKTOP
        var plan = NativeStream.Select(request, controllerCanH264, idleNotices, mobileWan, SignedOut, fps, maxWidth);
        bool liveDesktop = plan.HasFlag(NativeStream.Codec.LiveDesktop);
        bool canPause = plan.HasFlag(NativeStream.Codec.Pause);
        bool interactive = plan.HasFlag(NativeStream.Codec.Interactive);
        bool preview = plan.HasFlag(NativeStream.Codec.Preview);
        bool deferEncoder = plan.HasFlag(NativeStream.Codec.Deferred);
        bool startEncoder = plan.HasFlag(NativeStream.Codec.StartEncoder);
        bool mobileRegions = plan.HasFlag(NativeStream.Codec.MobileRegions);
        bool desktopRegions = plan.HasFlag(NativeStream.Codec.DesktopRegions);
#else
        bool liveDesktop = idleNotices && !mobileWan && !SignedOut;
        bool canPause = liveDesktop && request.Args.TryGetProperty("desktopPause", out var pause) && pause.ValueKind == JsonValueKind.True;
        bool interactive = liveDesktop && fps == StreamPolicy.MaximumFps &&
            request.Args.Int("interactiveFps") == StreamPolicy.InteractiveFps;
        bool preview = controllerCanH264 && request.DesktopGeneration > 0 &&
            request.Args.TryGetProperty("followDesktop", out var follow) && follow.ValueKind == JsonValueKind.True;
        bool deferEncoder = preview && SignedOut, startEncoder = controllerCanH264;
        bool mobileRegions = mobileWan && !controllerCanH264 && maxWidth == 1280 &&
            request.Args.TryGetProperty("jpegRegions", out var regions) && regions.ValueKind == JsonValueKind.True;
        bool desktopRegions = interactive && request.Args.TryGetProperty("jpegRegions", out var patches) &&
            patches.ValueKind == JsonValueKind.True;
#endif
        bool locked = SignedOut && UnattendedSupport.IsLockScreenOnly;
        long sessionStart = locked ? sessionSnapshot?.Invoke().StartedUtc?.UtcTicks ?? 0 : 0;
        long nextClockCheck = 0, capturedAt = 0;
        bool awaitingPaint = false;
        int polls = 0, busy = 0, offDesktop = 0;
        long maxCapture = 0, maxWait = 0;
        long? firstClockMs = null, firstSwitchMs = null, lastBlackMs = null;
        void CheckClock()
        {
            if (!locked || Environment.TickCount64 < nextClockCheck || ct.IsCancellationRequested ||
                sessionSnapshot?.Invoke() is not { Connected: true, StartedUtc: { } active } || active.UtcTicks != sessionStart) return;
            nextClockCheck = Environment.TickCount64 + (awaitingPaint ? 35 : 250);
            if (SignedOutDesktop.DismissClock(sessionStart) && awaitingPaint)
                firstClockMs ??= Environment.TickCount64 - capturedAt;
        }
        long nextWake = Environment.TickCount64 + 15000;
        void OnAcknowledgement()
        {
            observe();
            if (!locked || Environment.TickCount64 < nextWake || ct.IsCancellationRequested) return;
            SignedOutDesktop.WakeDisplay();
            nextWake = Environment.TickCount64 + 15000;
        }
        // Only the verified desktop pipe may opt into service-driven sampling.
        long generation = tls is System.IO.Pipes.NamedPipeServerStream && request.DesktopGeneration > 0 &&
            request.Args.TryGetProperty("servicePull", out var pull) && pull.ValueKind == JsonValueKind.True
            ? request.DesktopGeneration : 0;
        await using var acknowledgements = new StreamAcknowledgements(tls, ct, OnAcknowledgement, interactive, generation);
        async Task NoSampleAsync()
        {
            await ReceiverWire.WriteStreamPacketAsync(tls, new(StreamPacketKind.Control, StreamAcknowledgements.NoSample,
                DateTimeOffset.UtcNow, 0, []), ct);
            await acknowledgements.AddAsync(StreamAcknowledgements.NoSample);
        }
        long sequence = 0; string? previousFingerprint = null; var state = new AdaptiveStreamState(acknowledgements)
        {
            RegionsEnabled = mobileRegions
        };
        async Task<bool> SendPictureAsync(CapturedDesktop picture, int rate)
        {
            int width = preview && sequence == 0 && generation > 0 && state.Codec == "jpeg"
                ? PreviewWidth(picture.Bitmap.Width, picture.Bitmap.Height, maxWidth) : 0;
            if (width == 0) return await SendAdaptiveFrameAsync(tls, picture, state, sequence, rate, maxWidth, quality, ct);
            using var scaler = new CaptureBuffer(jpegWidth: width);
            previousFingerprint = null;
            var starter = picture with { Bitmap = scaler.PrepareJpeg(picture.Bitmap), OwnsBitmap = false };
            return await SendAdaptiveFrameAsync(tls, starter, state, sequence, rate, maxWidth, quality, ct);
        }

        using var captureBuffer = new CaptureBuffer(mobileWan && !controllerCanH264 ? maxWidth : 0, liveDesktop && controllerCanH264,
            allowPrivileged: handoff != null, deferGpu: preview);
        using var reader = generation > 0 && SignedOut && UnattendedSupport.ServiceDesktopWorker
            ? new SignedOutDesktop.Reader() : null;
#if !RD_NATIVE_DESKTOP
        int repaintRetries = 0;
        void ResumeOnInput()
        {
            // A previous stall can leave pacing at 1 fps. The first DXGI frame
            // after input may still predate the repaint, so resume at the requested cap.
            // Full-frame encoding cost does not predict the cost of the next small patch.
            if (pacing.FramesPerSecond < fps || state.RegionsEnabled && interactive) pacing = new(fps);
            repaintRetries = captureBuffer.UsesGpu ? 4 : 2;
            if (interactive && state.Encoder != null) state.InteractiveUntil = Environment.TickCount64 + 150;
        }
#endif
        BitmapCaptureResult Capture(string? fingerprint, CaptureBuffer? buffer)
        {
            ct.ThrowIfCancellationRequested();
            if (generation > 0 && tls is System.IO.Pipes.NamedPipeServerStream { IsConnected: false })
                throw new IOException("Desktop pipe closed.");
            long start = WanLatency.Timestamp();
            var result = reader != null && buffer != null ? reader.Capture(monitor, fingerprint, buffer, awaitingPaint) :
                DesktopCapture.CaptureBitmap(monitor, fingerprint, buffer);
            if (start != 0 && result.Capture is { } desktop)
            {
                WanLatency.Frame("captureStart", sequence, desktop.CapturedUtc, start);
                if (buffer != null && buffer.GpuReadyTicks >= start)
                    WanLatency.Frame("gpuReady", sequence, desktop.CapturedUtc, buffer.GpuReadyTicks);
                WanLatency.Frame("capture", sequence, desktop.CapturedUtc);
                WanLatency.Frame(desktop.CaptureMethod switch { "WGC" => "wgc", "DXGI" => "gpu", _ => "gdi" }, sequence, desktop.CapturedUtc);
            }
            return result;
        }
        Task<H264Encoder>? preparing = null;
        void PrepareSignInEncoder(CapturedDesktop picture)
        {
            // The first visible JPEG must already be on the pipe before loading the encoder.
            awaitingPaint = false;
            var source = picture.Bitmap.Size;
            var target = H264Dimensions(picture, maxWidth);
            preparing = Task.Run(() => new H264Encoder(source.Width, source.Height, target.Width, target.Height,
                fps, quality, preferHardware: false));
        }
        long epoch = Volatile.Read(ref captureEpoch);
#if !RD_NATIVE_DESKTOP
        int unchanged = 0;
#endif
        try
        {
            if (locked) SignedOutDesktop.WakeLockedDisplay();
            while (SignedOut && !DesktopCapture.SignInDesktopIsActive)
            {
                if (UnattendedSupport.DesktopPending) { await handoff!(tls, request, null, ct); return; }
                CheckClock();
                await Task.Delay(25, ct);
            }
            while (WaitingForRestart && !DesktopCapture.UserDesktopIsActive)
                await Task.Delay(100, ct);
            BitmapCaptureResult firstResult;
            // Hand off the first frame before initializing desktop duplication.
            var firstBuffer = WaitingForRestart ? null : captureBuffer;
            var firstStarted = System.Diagnostics.Stopwatch.GetTimestamp();
            try { firstResult = Capture(null, firstBuffer); }
            catch (Exception ex) { await Wire.WriteAsync(tls, Reply.Failure(request.Id, "stream_failed", ex.Message), ct); return; }
            capturedAt = Environment.TickCount64;
            previousFingerprint = firstResult.Fingerprint;
            if (firstResult.Capture is not { } first)
            {
                await Wire.WriteAsync(tls, Reply.Failure(request.Id, "stream_failed", "Desktop capture returned no frame."), ct); return;
            }

            using (first)
            {
                if (locked) SignedOutDesktop.Clock.FrameCaptured(sessionStart);
                var size = H264Dimensions(first, maxWidth);
                bool patchesAllowed = desktopRegions && size == (first.Bitmap.Width, first.Bitmap.Height);
                async Task SendFirstAsync()
                {
                    var start = Reply.Success(request.Id, new { type = "stream_started", codec = state.Codec, encoder = state.Encoder?.Name,
                        captureToReplyMs = Environment.TickCount64 - capturedAt, userDesktopWaitMs,
                        capture = first.CaptureMethod, reason = state.FallbackReason, geometry = first.Geometry, signedOut = SignedOut,
                        jpegRegions = preview ? patchesAllowed : state.RegionsEnabled, streamIdle = idleNotices });
                    await Wire.WriteAsync(tls, start, ct);
                    // A black lock surface is not a live input target. Keep the existing black
                    // viewer and request another sample without encoding or transmitting pixels.
                    awaitingPaint = reader != null && preview && !DesktopCapture.HasVisiblePixels(first.Bitmap);
                    if (awaitingPaint) state.Geometry = first.Geometry;
                    if (!awaitingPaint && await SendPictureAsync(first, fps)) sequence++;
                    else if (generation > 0) await NoSampleAsync();
                }
                // The new desktop has already been authorized. Show it before cold GPU/codec startup.
                if (preview) await SendFirstAsync();
                if (deferEncoder)
                {
                    if (!awaitingPaint) PrepareSignInEncoder(first);
                }
                else if (startEncoder)
                {
                    try
                    {
                        state.Encoder = new H264Encoder(first.Bitmap.Width, first.Bitmap.Height, size.Width, size.Height, fps, quality, preferHardware: !SignedOut);
                        state.Codec = "h264";
                        state.RegionsEnabled = patchesAllowed && CanPatchDesktop(first.CaptureMethod, first.Bitmap.Size, size);
                    }
                    catch (Exception ex) { state.FallbackReason = "x264 unavailable: " + ex.Message; }
                }
                if (!preview) await SendFirstAsync();
                else if (state.Encoder != null)
                {
                    previousFingerprint = null;
                    state.RegionsEnabled = patchesAllowed;
                    await SendCodecChangeAsync(tls, state, ct);
                }
                status?.Invoke($"Live screen stream active ({state.Codec}). Target {fps} fps.");
                var firstWait = SignInRepaintDelay(awaitingPaint, Environment.TickCount64 - capturedAt,
                    System.Diagnostics.Stopwatch.GetElapsedTime(firstStarted)) ?? TimeSpan.FromMilliseconds(1000d / fps);
                if (firstWait > TimeSpan.Zero) await Task.Delay(firstWait, ct);
            }

            while (!ct.IsCancellationRequested)
            {
                if (Shutdown.IsCancellationRequested) { await SendShutdownAsync(tls, ct); return; }
                if (SignedOut && UnattendedSupport.DesktopPending && !DesktopCapture.SignInDesktopIsActive)
                {
                    await handoff!(tls, request, acknowledgements, ct);
                    return;
                }
                if (SignedOut && !DesktopCapture.SignInDesktopIsActive)
                {
                    if (awaitingPaint) { offDesktop++; firstSwitchMs ??= Environment.TickCount64 - capturedAt; }
                    reader?.ReleaseScreen();
                    CheckClock();
                    previousFingerprint = null;
                    await Task.Delay(awaitingPaint && Environment.TickCount64 - capturedAt < 3000 ? 12 : 100, ct);
                    continue;
                }
                var started = System.Diagnostics.Stopwatch.StartNew();
                await acknowledgements.ObserveAsync();
                if (idleNotices && Environment.TickCount64 - state.LastSend >= 2000)
                {
                    // Confirm the capture loop is alive without sending an unchanged desktop.
                    await ReceiverWire.WriteStreamPacketAsync(tls, new StreamPacket(StreamPacketKind.Control, -1,
                        DateTimeOffset.UtcNow, 0, """{"type":"stream_idle"}"""u8.ToArray()), ct);
                    await acknowledgements.AddAsync(-1);
                    state.LastSend = Environment.TickCount64;
                }
                // screen.stream requests the first capture. Each subsequent attempt requires
                // the service's generation-bound reply, even after an unchanged sample.
                if (generation > 0) await acknowledgements.DrainAsync();
                long currentEpoch = Volatile.Read(ref captureEpoch);
                if (currentEpoch != epoch)
                {
                    previousFingerprint = null; epoch = currentEpoch; state.ResetRegions();
#if RD_NATIVE_DESKTOP
                    pacing.ResetIdle();
#else
                    unchanged = 0;
#endif
                }
                BitmapCaptureResult capture;
#if RD_NATIVE_DESKTOP
                captureBuffer.WaitForRepaint = pacing.WaitForRepaint(captureBuffer.UsesGpu);
#else
                captureBuffer.WaitForRepaint = repaintRetries > 0 || captureBuffer.UsesGpu && Environment.TickCount64 < state.InteractiveUntil;
#endif
                long sampleStart = Environment.TickCount64;
                if (awaitingPaint) { polls++; maxWait = Math.Max(maxWait, started.ElapsedMilliseconds); }
                try { capture = Capture(previousFingerprint, captureBuffer); }
                catch (Exception ex) when (canPause && ex is (InputBlockedException or InvalidOperationException or System.ComponentModel.Win32Exception) &&
                    !SignedOutDesktop.SessionEnding && !DesktopCapture.UserDesktopIsActive)
                {
                    captureBuffer.ResetAfterDesktopSwitch();
                    previousFingerprint = null;
                    state.ResetRegions();
                    await WaitForUserDesktopAsync(tls, acknowledgements,
                        static () => DesktopCapture.UserDesktopIsActive || SignedOutDesktop.SessionEnding, ct);
                    if (generation > 0) await NoSampleAsync();
                    continue;
                }
                catch (Exception ex) when (SignedOut && ex is InputBlockedException or InvalidOperationException or System.ComponentModel.Win32Exception)
                {
                    if (awaitingPaint) busy++;
                    reader?.ReleaseScreen();
                    previousFingerprint = null;
                    if (generation > 0) await NoSampleAsync();
                    await Task.Delay(awaitingPaint && Environment.TickCount64 - capturedAt < 3000 ? 12 : 100, ct);
                    continue;
                }
                if (awaitingPaint) maxCapture = Math.Max(maxCapture, Environment.TickCount64 - sampleStart);
                if (awaitingPaint && reader != null && capture.Capture == null) lastBlackMs = Environment.TickCount64 - capturedAt;
                previousFingerprint = capture.Fingerprint;
                if (locked) SignedOutDesktop.Clock.FrameCaptured(sessionStart);
                bool sent = false;
                if (capture.Capture is { } current)
                {
                    using var picture = current;
                    // Deliver the first lock-screen repaint before starting a new decoder.
                    if (sequence > 1 && preparing is { IsCompleted: true } codec)
                    {
                        preparing = null;
                        try { state.Encoder = await codec; }
                        catch (Exception ex) { state.FallbackReason = "x264 unavailable: " + ex.Message; }
                        if (state.Encoder != null && state.Geometry == current.Geometry && first.Geometry == current.Geometry)
                        {
                            state.Codec = "h264";
                            await SendCodecChangeAsync(tls, state, ct);
                        }
                        else { state.Encoder?.Dispose(); state.Encoder = null; }
                    }
                    if (awaitingPaint && idleNotices && DesktopCapture.HasVisiblePixels(picture.Bitmap))
                    {
                        var repaint = new LockRepaintTiming(Environment.TickCount64 - capturedAt, polls, busy, offDesktop,
                            maxCapture, maxWait, firstClockMs, firstSwitchMs, lastBlackMs);
                        await SendStreamControlAsync(tls, acknowledgements,
                            new { type = "stream_idle", desktopGeneration = generation, repaint }, ct, frameFollows: true);
                    }
                    sent = await SendPictureAsync(picture, pacing.FramesPerSecond);
                    if (sent && awaitingPaint) PrepareSignInEncoder(picture);
#if RD_NATIVE_DESKTOP
                    if (!sent) pacing.ResetIdle();
#else
                    unchanged = 0;
#endif
                }
                if (sent) sequence++;
                else if (generation > 0) await NoSampleAsync();
                // Compositor waits are already included in elapsed time.
                double copyMs = idleNotices && controllerCanH264 && capture.Capture is { CaptureMethod: "GDI" or "WGC" } screen ? screen.CopyMs : 0;
                bool canBurst = interactive && state.Encoder != null;
#if RD_NATIVE_DESKTOP
                await pacing.WaitAsync(started, captureWake, sent, captureBuffer.UsesGpu, canBurst,
                    state.RegionsEnabled && interactive, copyMs,
                    SignInRepaintDelay(awaitingPaint, Environment.TickCount64 - capturedAt, started.Elapsed), ct);
                state.InteractiveUntil = pacing.InteractiveUntil;
#else
                if (SignInRepaintDelay(awaitingPaint, Environment.TickCount64 - capturedAt, started.Elapsed) is { } delay)
                {
                    if (await captureWake.WaitAsync(delay, ct)) ResumeOnInput();
                    continue;
                }
                if (!sent)
                {
                    // DXGI can wake before the repaint, even with an identical JPEG region.
                    // Only a transmitted frame should consume the input wake-up.
                    if (repaintRetries > 0)
                    {
                        repaintRetries--;
                        if (!captureBuffer.UsesGpu) await captureWake.WaitAsync(8, ct);
                    }
                    else
                    {
                        unchanged = await IdlePolicy.WaitForChangeAsync(captureWake, unchanged, fps, pacing.FramesPerSecond, ct);
                        if (unchanged == 0) ResumeOnInput();
                    }
                    continue;
                }
                repaintRetries = 0;
                pacing.Observe(started.Elapsed - TimeSpan.FromMilliseconds(copyMs));
                // Input can arrive while a moving desktop is already at 30 fps.
                // Interrupt that wait and sample the next few repaints at display cadence.
                TimeSpan wait = pacing.DelayAfter(started.Elapsed, canBurst && Environment.TickCount64 < state.InteractiveUntil);
                if ((canBurst || pacing.FramesPerSecond < fps) && (wait > TimeSpan.Zero || captureWake.CurrentCount > 0))
                {
                    if (!await captureWake.WaitAsync(wait, ct)) continue;
                    ResumeOnInput();
                    wait = pacing.DelayAfter(started.Elapsed, canBurst);
                }
                if (wait > TimeSpan.Zero) await Task.Delay(wait, ct);
#endif
            }
        }
        catch (Exception ex) when (ex is not (IOException or OperationCanceledException))
        {
            try
            {
                // The authenticated user pipe can retire before its notice and video encoder close.
                bool ending = generation > 0 && handoff == null && SignedOutDesktop.SessionEnding && !DesktopCapture.UserDesktopIsActive;
                byte[] payload = JsonSerializer.SerializeToUtf8Bytes(new { type = "stream_error", error = ending ? "desktop_ending" : "stream_failed", message = ex.Message }, Json.Options);
                await ReceiverWire.WriteStreamPacketAsync(tls, new StreamPacket(StreamPacketKind.Control, -1, DateTimeOffset.UtcNow, 0, payload), ct);
            }
            catch { }
        }
        finally
        {
#if RD_NATIVE_DESKTOP
            state.Sender.Dispose();
#else
            state.ResetRegions();
#endif
            state.Encoder?.Dispose();
            if (preparing != null)
            {
                try { (await preparing).Dispose(); }
                catch (Exception) { } // Encoder initialization failed after the source retired.
            }
        }
    }

    // Keep ACKs and cancellation live without capturing pixels from a different desktop.
    internal async Task WaitForUserDesktopAsync(Stream stream, StreamAcknowledgements acks, Func<bool> ready, CancellationToken ct)
    {
        long next = 0;
        do
        {
            if (Environment.TickCount64 >= next)
            {
                await SendStreamControlAsync(stream, acks, new { type = "stream_idle", desktopUnavailable = true }, ct);
                next = Environment.TickCount64 + 1000;
            }
            await Task.Delay(100, ct);
        } while (!Shutdown.IsCancellationRequested && !ready());
    }

    private sealed class AdaptiveStreamState(StreamAcknowledgements acknowledgements)
    {
        public StreamAcknowledgements Acknowledgements { get; } = acknowledgements;
        public H264Encoder? Encoder;
        public string Codec = "jpeg";
        public string? FallbackReason;
        public DesktopGeometry? Geometry;
        public bool RegionsEnabled;
        public long InteractiveUntil;
        public long LastSend;
#if RD_NATIVE_DESKTOP
        public readonly NativeSender Sender = new();
        public void ResetRegions() => Sender.ResetRegions();
#else
        public int SlowFrames;
        public JpegRegions? Regions;
        public void ResetRegions() { Regions?.Dispose(); Regions = null; }
#endif
    }

    private async Task<bool> SendAdaptiveFrameAsync(Stream tls, CapturedDesktop capture, AdaptiveStreamState state, long sequence, int fps, int maxWidth, int quality, CancellationToken ct)
    {
        if (state.Geometry != null && state.Geometry != capture.Geometry)
        {
            if (!SignedOut) throw new IOException("Display layout changed; reopen the stream to negotiate its geometry.");
            state.Encoder?.Dispose(); state.Encoder = null; state.Codec = "jpeg";
            await SendStreamControlAsync(tls, state.Acknowledgements, new { type = "stream_geometry", codec = state.Codec, geometry = capture.Geometry, signedOut = true }, ct);
        }
        state.Geometry = capture.Geometry;
        WanLatency.Frame("encodeStart", sequence, capture.CapturedUtc);
#if RD_NATIVE_DESKTOP
        byte[]? frame = state.Sender.Encode(capture, state.Encoder, sequence, fps, maxWidth, quality,
            state.RegionsEnabled, Environment.TickCount64 < state.InteractiveUntil, out var fallback);
        if (frame == null) return false;
        if (fallback != NativeSender.Fallback.None)
        {
            state.FallbackReason = fallback == NativeSender.Fallback.Slow
                ? $"H.264 encode exceeded {StreamPolicy.H264EncodeBudgetMs(fps):F0} ms for {StreamPolicy.H264SlowFrameCount} frames"
                : "H.264 encode failed: Failed to encode the H.264 frame.";
            state.Encoder?.Dispose(); state.Encoder = null; state.Codec = "jpeg";
            await SendCodecChangeAsync(tls, state, ct);
        }
        if (state.RegionsEnabled) WanLatency.VideoSize(sequence, frame[4] == (byte)StreamPacketKind.JpegRegion,
            frame.Length - 4 - NativeStream.HeaderBytes);
        WanLatency.Frame("send", sequence, capture.CapturedUtc);
        await tls.WriteAsync(frame, ct);
        await tls.FlushAsync(ct);
#else
        byte[]? bytes = null; StreamPacketKind kind = StreamPacketKind.Jpeg; double encodeMs = capture.TotalCaptureMs;
        // Compare against the last transmitted desktop, including full H.264 frames.
        // A small repaint can skip a full conversion and hardware encode.
        Rectangle? region = null;
        if (state.RegionsEnabled && (state.Codec != "h264" || capture.CaptureMethod is "WGC" or "DXGI") &&
            capture.Bitmap.Width <= maxWidth && capture.Bitmap.Height <= ushort.MaxValue)
        {
            region = (state.Regions ??= new JpegRegions()).Update(capture.Bitmap, capture.Geometry.LayoutId);
            if (region is { IsEmpty: true }) return false;
            if (state.Codec == "h264" && region is { } dirty)
            {
                // Sustained motion compresses better as video. Only spend extra bandwidth on the first repaints.
                int divisor = Environment.TickCount64 < state.InteractiveUntil ? 4 : 64;
                if (dirty.Width * dirty.Height > capture.Bitmap.Width * capture.Bitmap.Height / divisor) region = null;
            }
        }
        else state.ResetRegions();
        if (region is { } rect)
        {
            using var crop = capture.Bitmap.Clone(rect, capture.Bitmap.PixelFormat);
            var patch = DesktopCapture.EncodeJpeg(capture with { Bitmap = crop }, maxWidth, state.Codec == "h264" ? 90 : quality, sequence, includeBase64: false);
            if (state.Codec != "h264" || patch.Bytes.Length <= 48 * 1024)
            {
                kind = StreamPacketKind.JpegRegion;
                bytes = new byte[4 + patch.Bytes.Length];
                BinaryPrimitives.WriteUInt16BigEndian(bytes, (ushort)rect.Left);
                BinaryPrimitives.WriteUInt16BigEndian(bytes.AsSpan(2), (ushort)rect.Top);
                patch.Bytes.CopyTo(bytes, 4);
                encodeMs = patch.Frame.CaptureEncodeMs;
            }
        }
        if (bytes == null && state.Codec == "h264" && state.Encoder != null)
        {
            try
            {
                var encoded = state.Encoder.Encode(capture.Bitmap, sequence); encodeMs = capture.TotalCaptureMs + encoded.EncodeMs;
                if (StreamPolicy.IsH264EncodeSlow(encoded.EncodeMs, fps)) state.SlowFrames++; else state.SlowFrames = 0;
                if (StreamPolicy.ShouldFallbackToJpeg(state.SlowFrames))
                {
                    state.FallbackReason = $"H.264 encode exceeded {StreamPolicy.H264EncodeBudgetMs(fps):F0} ms for {StreamPolicy.H264SlowFrameCount} frames";
                    state.Encoder.Dispose(); state.Encoder = null; state.Codec = "jpeg"; state.SlowFrames = 0;
                    await SendCodecChangeAsync(tls, state, ct);
                }
                else { kind = StreamPacketKind.H264; bytes = encoded.Data; }
            }
            catch (Exception ex)
            {
                state.FallbackReason = "H.264 encode failed: " + ex.Message;
                state.Encoder?.Dispose(); state.Encoder = null; state.Codec = "jpeg"; state.SlowFrames = 0;
                await SendCodecChangeAsync(tls, state, ct);
            }
        }
        if (bytes == null && state.Codec == "jpeg")
        {
            var encoded = DesktopCapture.EncodeJpeg(capture, maxWidth, quality, sequence, includeBase64: false);
            bytes = encoded.Bytes; encodeMs = encoded.Frame.CaptureEncodeMs;
        }
        if (bytes is null) throw new InvalidOperationException("Adaptive stream produced no frame.");
        if (state.RegionsEnabled) WanLatency.VideoSize(sequence, kind == StreamPacketKind.JpegRegion, bytes.Length);
        WanLatency.Frame("send", sequence, capture.CapturedUtc);
        await ReceiverWire.WriteStreamPacketAsync(tls, new StreamPacket(kind, sequence, capture.CapturedUtc, encodeMs, bytes), ct);
#endif
        state.LastSend = Environment.TickCount64;
        await state.Acknowledgements.AddAsync(sequence);
        return true;
    }

    private async Task SendCodecChangeAsync(Stream tls, AdaptiveStreamState state, CancellationToken ct)
        => await SendStreamControlAsync(tls, state.Acknowledgements, new { type = "codec_changed", codec = state.Codec, reason = state.FallbackReason }, ct);

    // A helper can exit halfway through a frame. Only put whole packets on the
    // service socket, and finish its outstanding ACKs before switching desktops.
    internal async Task RelayScreenPacketsAsync(Stream network, Stream desktop, CancellationToken local, CancellationToken ct)
    {
        await using var acks = new StreamAcknowledgements(network, ct, observe, interactive: true);
        await ForwardFramesAsync(network, desktop, acks, local, ct);
        await SendStreamControlAsync(network, acks, new { type = "desktop_switching", followDesktop = true }, ct);
    }

    internal static async Task<long> ForwardFramesAsync(Stream network, Stream desktop, StreamAcknowledgements acks,
        CancellationToken local, CancellationToken ct, long? next = null, long captureGeneration = 0, Func<bool>? current = null,
        Action? retireDesktop = null)
    {
        while (!local.IsCancellationRequested)
        {
            StreamPacket packet;
            try { packet = await ReceiverWire.ReadStreamPacketAsync(desktop, local); }
            catch (Exception ex) when (ex is IOException or OperationCanceledException && !ct.IsCancellationRequested) { break; }
            if (local.IsCancellationRequested || ct.IsCancellationRequested || current?.Invoke() == false) break;
#if RD_NATIVE_DESKTOP
            long following = next ?? -1;
            var action = NativeStream.Packet(packet.Sequence, captureGeneration,
                packet.Kind == StreamPacketKind.Control ? 1 : 0, packet.Payload.Length, ref following);
            if (action == NativeStream.Forward.Invalid) break;
            if (action.HasFlag(NativeStream.Forward.Sample))
            {
#else
            if (packet.Sequence == StreamAcknowledgements.NoSample)
            {
                if (captureGeneration <= 0 || packet.Kind != StreamPacketKind.Control || packet.Payload.Length != 0) break;
#endif
                await acks.ObserveAsync();
            }
            else
            {
                if (packet.Kind == StreamPacketKind.Control)
                {
                    var control = JsonSerializer.Deserialize<JsonElement>(packet.Payload, Json.Options);
                    if (control.Str("type") == "stream_error")
                    {
                        if (captureGeneration > 0 && control.Str("error") == "desktop_ending") retireDesktop?.Invoke();
                        break;
                    }
                }
#if RD_NATIVE_DESKTOP
                var output = action.HasFlag(NativeStream.Forward.Renumber) ? packet with { Sequence = following - 1 } : packet;
                if (next.HasValue) next = following;
#else
                var output = next.HasValue && packet.Sequence >= 0 ? packet with { Sequence = next.Value } : packet;
                if (next.HasValue && packet.Sequence >= 0) next++;
#endif
                await ReceiverWire.WriteStreamPacketAsync(network, output, ct);
                await acks.AddAsync(output.Sequence);
            }
            if (local.IsCancellationRequested || ct.IsCancellationRequested || current?.Invoke() == false) break;
            try
            {
#if RD_NATIVE_DESKTOP
                if (action.HasFlag(NativeStream.Forward.Grant))
#else
                if (captureGeneration > 0 && packet.Sequence != -1)
#endif
                    await Wire.WriteAsync(desktop, new { sequence = packet.Sequence, capture = captureGeneration }, local);
                else await Wire.WriteAsync(desktop, new { sequence = packet.Sequence }, local);
            }
            catch (Exception ex) when (ex is IOException or OperationCanceledException && !ct.IsCancellationRequested) { break; }
        }
        ct.ThrowIfCancellationRequested();
        return next ?? 0;
    }

    internal async Task SendStreamControlAsync(Stream tls, StreamAcknowledgements acknowledgements, object control, CancellationToken ct, bool frameFollows = false)
    {
        await acknowledgements.DrainAsync();
        byte[] payload = JsonSerializer.SerializeToUtf8Bytes(control, Json.Options);
        await ReceiverWire.WriteStreamPacketAsync(tls, new StreamPacket(StreamPacketKind.Control, -1, DateTimeOffset.UtcNow, 0, payload), ct);
        // The ordered queue can acknowledge the geometry and its first frame together.
        await acknowledgements.AddAsync(-1);
        if (!frameFollows) await acknowledgements.DrainAsync();
    }

    internal static bool CanPatchDesktop(string method, Size source, (int Width, int Height) encoded) =>
        method is "WGC" or "DXGI" && encoded == (source.Width, source.Height);

    private static (int Width, int Height) H264Dimensions(CapturedDesktop capture, int maxWidth)
    {
#if RD_NATIVE_DESKTOP
        return NativeCapture.Dimensions(capture.Bitmap.Size, maxWidth, true);
#else
        int width = maxWidth <= 0 ? capture.Bitmap.Width : Math.Min(capture.Bitmap.Width, Math.Clamp(maxWidth, 320, 3840));
        width = Math.Max(2, width & ~1);
        int height = Math.Max(2, (int)Math.Round(capture.Bitmap.Height * (double)width / capture.Bitmap.Width) & ~1);
        return (width, height);
#endif
    }

}

public sealed partial class AgentServer
{
    private async Task<Reply> ExecuteAsync(Request r, CancellationToken grant)
    {
        using var cts = CancellationTokenSource.CreateLinkedTokenSource(stop.Token, grant); cts.CancelAfter(TimeSpan.FromSeconds(Math.Clamp(r.TimeoutSeconds, 1, 300)));
        running[r.Id] = cts; var begin = DateTimeOffset.UtcNow; Reply reply;
        bool noisy = r.Operation is "ui.input" or "upload.chunk" or "file.read" || r.Operation.StartsWith("clipboard.", StringComparison.Ordinal);
        if (!noisy) Status?.Invoke($"{begin:HH:mm:ss}  {r.Operation}  {r.Id[..8]}");
        try
        {
            cts.Token.ThrowIfCancellationRequested();
            if (r.Operation == "ui.input") WanLatency.Input("arrival", r.Args);
            // Start draining pre-click frames while the helper applies the paired click.
            // The normal wake after injection still requests the actual repaint.
            if (r.Operation == "ui.input" && r.Args.Str("kind") == "batch" &&
                r.Args.TryGetProperty("events", out var events) && events.ValueKind == JsonValueKind.Array &&
                events.GetArrayLength() == 2 && Operations.IsStationaryClick(events[0], events[1])) WakeCapture(false);
            object? result;
            if (WindowsAdmin.IsInstallationTask(r.Operation))
            {
                if (!CanMaintainInstallation() || r.Args.ValueKind != JsonValueKind.Object || r.Args.EnumerateObject().Any())
                    throw new UnauthorizedAccessException();
                result = await SupportPlatform.BrokerCallAsync(r.Operation, new { }, cts.Token);
            }
            else result = await Operations.ExecuteAsync(r.Operation, r.Args, cts.Token);
            if (r.Operation == "ui.input") WanLatency.Input("applied", r.Args);
            reply = Reply.Success(r.Id, result);
            if (r.Operation.StartsWith("ui.", StringComparison.Ordinal) && !(r.Operation == "ui.input" && r.Args.Str("kind") is "pointer" or "pointerLeave")) WakeCapture(false);
        }
        catch (OperationCanceledException) { reply = Reply.Failure(r.Id, "cancelled_or_timeout", "Operation cancelled or its deadline expired. Inspect state before retrying a mutation."); }
        catch (InputBlockedException ex) { reply = Reply.Failure(r.Id, "input_blocked", ex.Message); }
        catch (UnauthorizedAccessException) { reply = Reply.Failure(r.Id, "permission_denied", "Windows denied access. An elevated operation may be required."); }
        catch (Exception ex) { reply = Reply.Failure(r.Id, "operation_failed", ex.Message); }
        finally { running.TryRemove(r.Id, out _); }
        if (!noisy) Operations.Record(r.Id, r.Operation, begin, reply.Ok, reply.Error, reply.Data); return reply;
    }
    private async Task StartMaintenanceAsync(CancellationToken requested = default)
    {
        if (!Operations.Maintenance.Enabled) return;
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(stop.Token, requested);
        try
        {
            await Operations.Maintenance.PrepareAsync(linked.Token);
            if (Operations.Maintenance.CurrentStatus.Active) Status?.Invoke("Administrator support ready for authorized support sessions.");
        }
        catch (Exception ex) { if (!stop.IsCancellationRequested) Status?.Invoke("Administrator support unavailable: " + ex.Message); }
    }
    public void Dispose()
    {
        TcpListener? activeListener;
        UdpClient? activeDiscovery;
        lock (transportLock)
        {
            if (Interlocked.Exchange(ref disposed, 1) != 0) return;
            Volatile.Write(ref listening, 0);
            transportGeneration++;
            activeListener = listener;
            activeDiscovery = discovery;
        }
        Pairing.Close(); stop.Cancel(); Internet?.Dispose(); receiverActivity.Dispose();
        if (automaticWan.Active) automaticWan.Stop().Wait(TimeSpan.FromSeconds(2));
        if (ownsMaintenance) Operations.Maintenance.Dispose(); else Operations.Maintenance.End();
        Native.ReleaseAllInput();
        try { activeListener?.Stop(); } catch { }
        try { activeDiscovery?.Dispose(); } catch { }
        updates.Dispose();
        Operations.Clipboard?.Dispose();
        Operations.Resources.Dispose();
    }
}

public sealed partial class RemoteClient
{
    private readonly ControllerAccess access = new();
    private readonly string? suppliedHash;
    private string controllerBinarySha256 => suppliedHash ?? ExecutableIdentity.Sha256;
    private readonly Func<Connection, CancellationToken, Task<Stream>> transportFactory;
    private readonly RpcConnectionPool commands, ownerCommands;
    private readonly SemaphoreSlim inputGate = new(1, 1);
    private readonly SemaphoreSlim inputWindow = new(4, 4);
    private readonly SemaphoreSlim updateGate = new(1, 1);
    private PersistentChannel? inputChannel;
    private PersistentChannel? updateChannel;
    private readonly SemaphoreSlim heartbeatGate = new(1, 1);
    private PersistentChannel? heartbeatChannel;
    private Connection? heartbeatRoute;
    private bool legacyHeartbeats;
    private int legacyUpdateOperations;
    public Connection Connection { get; private set; }
    internal JsonElement StreamNegotiation { get; private set; }
    private sealed record VideoStart(DesktopHandoffTiming Timing, long ReceivedAt);
    private volatile VideoStart? videoStart;
    private void ObserveVideoStart(JsonElement config, long generation)
    {
        videoStart = null;
        if (!config.TryGetProperty("desktopTiming", out var value)) return;
        try
        {
            if (value.Deserialize<DesktopHandoffTiming>(Json.Options) is { } timing && timing.Generation == generation)
                videoStart = new(timing, Environment.TickCount64);
        }
        catch (JsonException) { } // Optional diagnostics must never interrupt video.
    }

    internal DesktopHandoffTiming? VideoTiming(long generation) =>
        videoStart is { } start && start.Timing.Generation == generation
            ? start.Timing with { GeometryToDisplayMs = Environment.TickCount64 - start.ReceivedAt } : null;
    internal bool SignInDesktopInput { get; set; }
    internal long DesktopGeneration { get; set; }
    internal bool ScreenShareOnly { get; set; }
    private volatile bool switchingDesktop;
    internal volatile bool UserDesktopPaused;
    internal volatile object InputEpoch = new();
    internal bool ScreenSwitchingDesktop { get => switchingDesktop || UserDesktopPaused; set => switchingDesktop = value; }
    internal bool RestoringLanAfterUpdate { get; set; }
    internal string ScreenTransportId { get; private set; } = "";
    internal string HeartbeatTransportId => heartbeatChannel?.Id ?? "";
    internal string HeartbeatRouteName { get; private set; } = "";
    internal string AdminRoot { get; set; } = Vault.DefaultRoot;
    public static string DefaultPath => Path.Combine(Vault.DefaultRoot, "controller.connection");
    public RemoteClient(Connection connection) : this(connection, transportFactory: null) { }
    internal RemoteClient(Connection connection, string controllerBinarySha256,
        Func<Connection, CancellationToken, Task<Stream>>? transportFactory = null) : this(connection, transportFactory)
    {
        UpdatePolicy.ValidateSha256(controllerBinarySha256, "controller executable");
        suppliedHash = controllerBinarySha256;
    }
    internal RemoteClient(Connection connection, Func<Connection, CancellationToken, Task<Stream>>? transportFactory)
    {
        Connection = connection ?? throw new ArgumentNullException(nameof(connection));
        if (!string.IsNullOrEmpty(connection.NativeLease))
            throw new InvalidOperationException("This support session belongs to the native Remote Debugger viewer.");
        discoverRoutes = transportFactory == null;
        this.transportFactory = transportFactory ?? ((target, ct) => OpenAuthenticatedTransportOnceAsync(target, AdminRoot, ct));
        commands = new(OpenTransportAsync);
        ownerCommands = new(OpenTransportAsync, capacity: 1);
    }
    public static RemoteClient Load(string? path = null) => new(JsonSerializer.Deserialize<Connection>(Vault.Read(path ?? DefaultPath), Json.Options)!)
        { AdminRoot = Path.GetDirectoryName(Path.GetFullPath(path ?? DefaultPath))! };
    private void RequireController()
    {
        if (discoverRoutes) new UpdateAdminStore(AdminRoot).RequireController();
    }
    public void Save(string? path = null)
    {
        var saved = Connection;
        if (saved.TemporaryWan == new DirectEndpoint(saved.DirectHost, saved.DirectPort))
            saved = saved with { DirectHost = "", DirectPort = 0 };
        lock (SavedGrantLock) Vault.Save(path ?? DefaultPath, JsonSerializer.SerializeToUtf8Bytes(saved, Json.Options));
    }
    internal static bool BinaryMatched(JsonElement heartbeat) =>
        heartbeat.TryGetProperty("binaryMatched", out var matched) && matched.ValueKind == JsonValueKind.True;

#if !RD_NATIVE_DESKTOP
    internal static bool WindowsSessionReady(JsonElement heartbeat) => heartbeat.Str("platform") != "android" &&
        heartbeat.TryGetProperty("session", out var session) && session.TryGetProperty("connected", out var connected) &&
        connected.ValueKind == JsonValueKind.True && (session.TryGetProperty("ready", out var ready)
            ? ready.ValueKind == JsonValueKind.True : session.Str("state", "connected") == "connected");

    // Older receivers explicitly block ordinary RPCs until their first upgrade.
    internal static bool RequiresLegacyUpdate(JsonElement heartbeat) =>
        heartbeat.Str("platform") != "android" && heartbeat.TryGetProperty("session", out var session) &&
        session.Str("state") == "synchronizing" && session.TryGetProperty("connected", out var connected) &&
        connected.ValueKind == JsonValueKind.True && !WindowsSessionReady(heartbeat) &&
        heartbeat.TryGetProperty("binaryMatched", out var matched) && matched.ValueKind == JsonValueKind.False;

    internal static bool CompatibleTarget(Connection target, JsonElement heartbeat) => target.IsAndroid
        ? heartbeat.Str("platform") == "android" && heartbeat.TryGetProperty("session", out var session) &&
          session.TryGetProperty("connected", out var connected) && connected.ValueKind == JsonValueKind.True &&
          session.TryGetProperty("ready", out var ready) && ready.ValueKind == JsonValueKind.True
        : WindowsSessionReady(heartbeat);
#endif
    public async Task PairAsync(string code, CancellationToken ct = default)
    {
        RequireController();
        ClosePhoneWan();
        await CloseHeartbeatChannelAsync().ConfigureAwait(false);
        await CloseInputChannelAsync().ConfigureAwait(false);
        await CloseUpdateChannelAsync().ConfigureAwait(false);
        if (await TryResumeSavedConnectionAsync(ct).ConfigureAwait(false)) return;
        SetPairedConnection(await PairingTransport.PairAsync(Connection, code, ct, AdminRoot,
            (route, error) => RouteFailed?.Invoke(this, route, error)).ConfigureAwait(false));
    }
    internal void SetPairedConnection(Connection paired)
    {
        Connection = paired;
        RestoringLanAfterUpdate = false;
#if RD_NATIVE_DESKTOP
        routing.Record(new(paired.DirectHost, paired.DirectPort), true);
#else
        failedRoutes.TryRemove($"{paired.DirectHost}:{paired.DirectPort}", out _);
#endif
    }
    public string ScreenRoute { get; private set; } = "";
#if !RD_NATIVE_DESKTOP
    internal async Task<IReadOnlyList<DirectEndpoint>> GetDirectEndpointsAsync(CancellationToken ct = default, bool includeWan = true)
    {
        if (Connection.RelayUrl.Length == 0) return [];
        bool automaticWan = includeWan && (!Connection.IsAndroid || AutomaticWan.Enabled(AdminRoot));
        WanLatency.Frame("candidatesStart", -1, DateTimeOffset.UnixEpoch);
        var data = Require(await CallAsync("connection.candidates", new { automaticWan }, ct, seconds: 10).ConfigureAwait(false));
        var target = Connection;
        reverseOffer = automaticWan && target.IsAndroid && target.PhoneWan?.Active != true
            ? ReadPhoneOffer(data) : null;
        WanLatency.Frame("candidatesReady", reverseOffer.HasValue ? 1 : 0, DateTimeOffset.UnixEpoch);
        if (includeWan && data.TryGetProperty("wan", out var discovered) && discovered.ValueKind == JsonValueKind.Object &&
            discovered.Deserialize<DirectEndpoint>(Json.Options) is { } wan && wan.Port is > 0 and < 65536 &&
            IPAddress.TryParse(wan.Host, out var address) && AutomaticWan.IsPublic(address) &&
            !IsLanAddress(wan.Host) && ReferenceEquals(target, Connection))
        {
            if (wan != target.TemporaryWan) failedRoutes.TryRemove($"{wan.Host}:{wan.Port}", out _);
            Connection = target with { TemporaryWan = wan };
        }
        else if (includeWan && target.DirectHost.Length == 0 && target.TemporaryWan != null && ReferenceEquals(target, Connection))
            Connection = target with { TemporaryWan = null };
        if (!data.TryGetProperty("candidates", out var candidates)) return [];
        return candidates.Deserialize<List<DirectEndpoint>>(Json.Options)?
            .Where(candidate => IsLanAddress(candidate.Host) && candidate.Port is > 0 and < 65536)
            .DistinctBy(candidate => $"{candidate.Host}:{candidate.Port}", StringComparer.OrdinalIgnoreCase)
            .Take(16)
            .ToArray() ?? [];
    }
    internal async Task<bool> TryPreferDirectAsync(IEnumerable<DirectEndpoint> candidates, CancellationToken ct = default,
        bool retryFailedRoutes = false, bool includeWan = true)
    {
        if (Connection.RelayUrl.Length == 0) return true;
        Connection relay = Connection;
        // A phone can still advertise its previous Wi-Fi socket after moving to cellular.
        // Give LAN first chance without spending two full retry windows before a callback.
        bool canCallBack = includeWan && relay.IsAndroid && reverseOffer.HasValue && !DirectOnly &&
            relay.Token.Length != 0 && AutomaticWan.Enabled(AdminRoot);
        async Task<DirectEndpoint?> Probe(DirectEndpoint candidate)
        {
            bool lan = IsLanAddress(candidate.Host);
            if (!(lan || candidate == relay.WanEndpoint || candidate == relay.TemporaryWan) ||
                candidate.Port is not (> 0 and < 65536) || (CoolingDown(candidate) && !retryFailedRoutes)) return null;
            using var attempt = CancellationTokenSource.CreateLinkedTokenSource(ct);
            attempt.CancelAfter(canCallBack ? TimeSpan.FromMilliseconds(lan ? 500 : 800)
                : TimeSpan.FromSeconds(retryFailedRoutes ? 5 : 2));
            var direct = relay with
            {
                Host = candidate.Host,
                Port = candidate.Port,
                RelayUrl = "",
                DirectHost = "",
                DirectPort = 0
            };
            try
            {
                await using var tls = await transportFactory(direct, attempt.Token).ConfigureAwait(false);
                var id = Guid.NewGuid().ToString();
                // Status is intentionally allowed before binary synchronization so
                // a newly paired controller can move the synchronization itself
                // onto the direct endpoint.
                await Wire.WriteAsync(tls, new Request(id, relay.Token, "status", Json.Element(new { }), 5, controllerBinarySha256), attempt.Token).ConfigureAwait(false);
                var reply = await Wire.ReadAsync<Reply>(tls, attempt.Token).ConfigureAwait(false);
                if (reply.Id == id && reply.Ok) return candidate;
            }
            catch (OperationCanceledException) when (!ct.IsCancellationRequested) { }
            catch (Exception) when (!ct.IsCancellationRequested) { }
            CoolDown(candidate.Host, candidate.Port);
            return null;
        }
        var endpoints = candidates.Where(c => IsLanAddress(c.Host)).Take(16)
            .Concat(includeWan ? new[] { relay.WanEndpoint, relay.TemporaryWan }.OfType<DirectEndpoint>() : []).Distinct();
        foreach (var group in endpoints.GroupBy(c => IsLanAddress(c.Host) ? 0 : c == relay.WanEndpoint ? 1 : 2))
        {
            WanLatency.Frame("probeStart", group.Key, DateTimeOffset.UnixEpoch);
            var results = await Task.WhenAll(group.Select(Probe)).ConfigureAwait(false);
            var preferred = results.FirstOrDefault(candidate => candidate != null);
            WanLatency.Frame(preferred == null ? "probeMiss" : "probeReady", group.Key, DateTimeOffset.UnixEpoch);
            if (preferred == null) continue;
            failedRoutes.TryRemove($"{preferred.Host}:{preferred.Port}", out _);
            ClosePhoneWan();
            Connection = Connection with { DirectHost = preferred.Host, DirectPort = preferred.Port };
            return true;
        }
        return includeWan && await TryPhoneWanAsync(relay, ct).ConfigureAwait(false);
    }
#endif
#if !RD_NATIVE_DESKTOP
    private static JsonElement CheckShutdown(JsonElement data)
    {
        if (data.Str("error") == "device_shutting_down" ||
            data.TryGetProperty("shuttingDown", out var flag) && flag.ValueKind == JsonValueKind.True)
            throw new RemoteOperationException("device_shutting_down", "The remote device is shutting down.");
        return data;
    }

    public async Task<JsonElement> HeartbeatAsync(CancellationToken ct = default)
    {
        if (discoverRoutes) await access.RequireAsync(AdminRoot, Connection.Fingerprint, ct).ConfigureAwait(false);
        RequireController();
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct); timeout.CancelAfter(TimeSpan.FromSeconds(20));
        await heartbeatGate.WaitAsync(timeout.Token).ConfigureAwait(false);
        try
        {
            await RestoreLanAfterUpdateAsync(timeout.Token).ConfigureAwait(false);
            if (legacyHeartbeats)
            {
                var legacy = Require(await CallAsync("session.heartbeat", ct: timeout.Token, seconds: 5).ConfigureAwait(false));
                HeartbeatRouteName = ActiveRoute;
                return CheckShutdown(legacy);
            }
            if (discoverRoutes) await RefreshRoutesIfNeededAsync(timeout.Token).ConfigureAwait(false);
            if (heartbeatChannel != null && heartbeatRoute != Connection)
            {
                await heartbeatChannel.DisposeAsync().ConfigureAwait(false); heartbeatChannel = null;
            }
            if (heartbeatChannel != null)
            {
                // Allow time to reconnect before Android's 30-second sharing grace expires.
                if (heartbeatRoute?.PhoneWan != null) timeout.CancelAfter(TimeSpan.FromSeconds(5));
                return CheckShutdown(Require(await heartbeatChannel.CallAsync("session.heartbeat", null, timeout.Token, 5).ConfigureAwait(false)));
            }
            string openingRoute = "";
            heartbeatChannel = new PersistentChannel(await OpenTransportAsync(timeout.Token, route => openingRoute = route).ConfigureAwait(false),
                Connection.Token, controllerBinarySha256, "session.heartbeat");
            heartbeatRoute = Connection;
            var data = CheckShutdown(await heartbeatChannel.OpenAsync(timeout.Token, 5).ConfigureAwait(false));
            HeartbeatRouteName = openingRoute;
            if (!data.TryGetProperty("persistent", out var persistent) || persistent.ValueKind != JsonValueKind.True)
            {
                await heartbeatChannel.DisposeAsync().ConfigureAwait(false); heartbeatChannel = null; legacyHeartbeats = true;
            }
            return data;
        }
        catch
        {
            var failed = heartbeatChannel; heartbeatChannel = null;
            if (failed != null) { try { await failed.DisposeAsync().ConfigureAwait(false); } catch { } }
            throw;
        }
        finally { heartbeatGate.Release(); }
    }
#endif
    private Task ClearCommandChannelsAsync() => Task.WhenAll(commands.ClearAsync(), ownerCommands.ClearAsync());
    internal async Task CloseHeartbeatChannelAsync()
    {
        await ClearCommandChannelsAsync().ConfigureAwait(false);
        await heartbeatGate.WaitAsync().ConfigureAwait(false);
        try { var channel = heartbeatChannel; heartbeatChannel = null; legacyHeartbeats = false; if (channel != null) await channel.DisposeAsync().ConfigureAwait(false); }
        finally { heartbeatGate.Release(); }
    }
#if !RD_NATIVE_DESKTOP
    public async Task EndSessionAsync(CancellationToken ct = default)
    {
        try { await EndSessionCoreAsync(ct).ConfigureAwait(false); }
        finally { ClosePhoneWan(); }
    }
    private async Task EndSessionCoreAsync(CancellationToken ct)
    {
        await CloseHeartbeatChannelAsync().ConfigureAwait(false);
        await CloseInputChannelAsync().ConfigureAwait(false);
        await CloseUpdateChannelAsync().ConfigureAwait(false);
        // A user can press End while the agent is between updater processes.
        // Keep the old session token solely to terminate the resumed listener.
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(50));
        while (true)
        {
            try { Require(await CallAsync("session.end", ct: deadline.Token, seconds: 35).ConfigureAwait(false)); return; }
            catch (Exception ex) when (ex is SocketException or IOException or AuthenticationException)
            {
                await Task.Delay(500, deadline.Token).ConfigureAwait(false);
            }
        }
    }
    public async Task DisconnectAsync(CancellationToken ct = default)
    {
        await CloseHeartbeatChannelAsync().ConfigureAwait(false);
        try { Require(await CallAsync("session.disconnect", ct: ct, seconds: 5).ConfigureAwait(false)); }
        finally
        {
            ClosePhoneWan();
            await CloseInputChannelAsync().ConfigureAwait(false);
            await CloseUpdateChannelAsync().ConfigureAwait(false);
        }
    }
#endif
    public async Task<Reply> CallAsync(string operation, object? args = null, CancellationToken ct = default, string? id = null, int seconds = 60)
    {
        RequireController();
        long generation = DesktopGeneration;
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct); timeout.CancelAfter(TimeSpan.FromSeconds(Math.Clamp(seconds, 1, 300) + 15));
        if (discoverRoutes) await RefreshRoutesIfNeededAsync(timeout.Token).ConfigureAwait(false);
        var target = Connection;
        var request = new Request(id ?? Guid.NewGuid().ToString(), target.Token, operation, args is JsonElement e ? e : Json.Element(args ?? new { }), seconds, controllerBinarySha256, DesktopGeneration: generation);
        // A forwarded socket stays with that desktop. The service must still receive its own requests.
        if (!target.IsAndroid && AgentServer.OwnerOperation(operation))
            return await ownerCommands.CallAsync(request, timeout.Token, target).ConfigureAwait(false);
        object key = !target.IsAndroid && generation > 0 ? (target, generation) : target;
        return await commands.CallAsync(request, timeout.Token, key).ConfigureAwait(false);
    }
    public async Task<Reply> SendInputAsync(object? args = null, CancellationToken ct = default, int? seconds = null, bool? fromSignInDesktop = null)
    {
        RequireController();
        var epoch = InputEpoch;
        void RequireCurrentDesktop()
        {
            if (UserDesktopPaused || epoch != InputEpoch) throw new OperationCanceledException("Windows changed desktops.");
        }
        RequireCurrentDesktop();
        bool signInDesktop = fromSignInDesktop ?? SignInDesktopInput;
        long generation = DesktopGeneration;
        int inputSeconds = seconds ?? SupportOperationTimeouts.InputSeconds(Json.Element(args ?? new { }).Str("kind"));
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(Math.Clamp(inputSeconds, 1, 300)));
        await inputWindow.WaitAsync(timeout.Token).ConfigureAwait(false);
        PersistentChannel? channel = null;
        try
        {
            Task<Reply> reply;
            await inputGate.WaitAsync(timeout.Token).ConfigureAwait(false);
            try
            {
                channel = inputChannel;
                if (channel == null)
                {
                    Stream transport = await OpenViewerTransportAsync(timeout.Token).ConfigureAwait(false);
                    channel = new PersistentChannel(transport, Connection.Token, controllerBinarySha256, "ui.input.open", generation);
                    await channel.OpenAsync(timeout.Token, inputSeconds).ConfigureAwait(false);
                    inputChannel = channel;
                }
                RequireCurrentDesktop();
                if (channel.Generation != generation || generation != DesktopGeneration)
                    throw new OperationCanceledException("Windows changed desktops.");
                var payload = Json.Element(args ?? new { });
                if (payload.Str("kind") == "batch" && !channel.SupportsInputBatches)
                {
                    Reply? last = null;
                    foreach (var item in payload.GetProperty("events").EnumerateArray())
                    {
                        RequireCurrentDesktop();
                        last = await (await channel.BeginCallAsync("ui.input", item, timeout.Token, inputSeconds, signInDesktop).ConfigureAwait(false)).ConfigureAwait(false);
                        if (!last.Ok) break;
                    }
                    return last ?? throw new ArgumentException("Empty input batch.");
                }
                reply = await channel.BeginCallAsync("ui.input", args, timeout.Token, inputSeconds, signInDesktop).ConfigureAwait(false);
            }
            finally { inputGate.Release(); }
            return await reply.ConfigureAwait(false);
        }
        catch
        {
            await inputGate.WaitAsync().ConfigureAwait(false);
            try
            {
                if (channel != null && ReferenceEquals(inputChannel, channel)) inputChannel = null;
                if (channel != null)
                {
                    try { await channel.DisposeAsync().ConfigureAwait(false); } catch { }
                }
            }
            finally { inputGate.Release(); }
            throw;
        }
        finally { inputWindow.Release(); }
    }

    /// <summary>Send update operations over one authenticated connection for the transfer lifetime.</summary>
    internal async Task<Reply> SendUpdateAsync(string operation, object? args = null, CancellationToken ct = default, int seconds = 60, ReadOnlyMemory<byte> binaryChunk = default)
    {
        RequireController();
        if (string.IsNullOrWhiteSpace(operation)) throw new ArgumentException("An update operation is required.", nameof(operation));
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(Math.Clamp(seconds, 1, 300)));
        await updateGate.WaitAsync(timeout.Token).ConfigureAwait(false);
        try
        {
            object? LegacyArgs()
            {
                if (binaryChunk.IsEmpty) return args;
                var metadata = args is JsonElement element ? element : Json.Element(args ?? new { });
                return new { transactionId = metadata.Str("transactionId"), offset = metadata.Long("offset"), data = Convert.ToBase64String(binaryChunk.Span) };
            }
            string legacyOperation = binaryChunk.IsEmpty ? operation : "update.chunk";
            if (Volatile.Read(ref legacyUpdateOperations) != 0)
                return await CallAsync(legacyOperation, LegacyArgs(), timeout.Token, seconds: seconds).ConfigureAwait(false);

            PersistentChannel? channel = updateChannel;
            try
            {
                if (channel == null)
                {
                    Stream transport = await OpenTransportAsync(timeout.Token).ConfigureAwait(false);
                    channel = new PersistentChannel(transport, Connection.Token, controllerBinarySha256, "update.open");
                    await channel.OpenAsync(timeout.Token, seconds).ConfigureAwait(false);
                    updateChannel = channel;
                }
                return channel.SupportsBinaryChunks || binaryChunk.IsEmpty
                    ? await channel.CallAsync(operation, args, timeout.Token, seconds, binaryChunk).ConfigureAwait(false)
                    : await channel.CallAsync(legacyOperation, LegacyArgs(), timeout.Token, seconds).ConfigureAwait(false);
            }
            catch (RemoteOperationException ex) when (IsLegacyUpdateChannelUnsupported(ex))
            {
                if (channel != null && ReferenceEquals(updateChannel, channel)) updateChannel = null;
                if (channel != null)
                {
                    try { await channel.DisposeAsync().ConfigureAwait(false); } catch { }
                }
                // Agents shipped before the persistent update channel still expose
                // the same authenticated update operations as one-shot RPCs. Keep
                // the transfer compatible without weakening authentication or the
                // update transaction checks.
                Volatile.Write(ref legacyUpdateOperations, 1);
                return await CallAsync(legacyOperation, LegacyArgs(), timeout.Token, seconds: seconds).ConfigureAwait(false);
            }
            catch
            {
                if (channel != null && ReferenceEquals(updateChannel, channel)) updateChannel = null;
                if (channel != null)
                {
                    try { await channel.DisposeAsync().ConfigureAwait(false); } catch { }
                }
                throw;
            }
        }
        finally { updateGate.Release(); }
    }
    internal async Task CloseInputChannelAsync()
    {
        await inputGate.WaitAsync().ConfigureAwait(false);
        try
        {
            PersistentChannel? channel = inputChannel;
            inputChannel = null;
            if (channel != null)
            {
                try { await channel.DisposeAsync().ConfigureAwait(false); } catch { }
            }
        }
        finally { inputGate.Release(); }
    }

    internal async Task CloseUpdateChannelAsync()
    {
        await updateGate.WaitAsync().ConfigureAwait(false);
        try
        {
            PersistentChannel? channel = updateChannel;
            updateChannel = null;
            if (channel != null)
            {
                try { await channel.DisposeAsync().ConfigureAwait(false); } catch { }
            }
        }
        finally
        {
            Volatile.Write(ref legacyUpdateOperations, 0);
            updateGate.Release();
        }
    }

    private static bool IsLegacyUpdateChannelUnsupported(RemoteOperationException ex) =>
        ex.Code == "binary_mismatch" ||
        (ex.Code == "operation_failed" && ex.Message.Contains("update.open", StringComparison.OrdinalIgnoreCase));
    internal async Task<Stream> OpenAuthenticatedTransportOnceAsync(Connection connection, string controllerRoot, CancellationToken ct, Stream? callback = null)
    {
        using var controllerCertificate = new UpdateAdminStore(controllerRoot).CreateClientCertificate();
        Stream transport = callback ?? await ConnectionTransport.OpenAsync(connection, ct, controllerRoot).ConfigureAwait(false);
#if RD_NATIVE_DESKTOP
        NativeTlsStream? tls = null;
#else
        SslStream? tls = null;
#endif
        try
        {
#if RD_NATIVE_DESKTOP
            string pin = connection.Fingerprint.ToUpperInvariant().Replace(":", "");
            tls = new NativeTlsStream(transport, false, cert => Safety.Equal(cert.GetCertHashString(HashAlgorithmName.SHA256), pin));
            await tls.AuthenticateAsync(controllerCertificate, false, ct).ConfigureAwait(false);
#else
            tls = new SslStream(transport, false, (_, cert, _, _) => cert != null &&
                Safety.Equal(Convert.ToHexString(SHA256.HashData(cert.GetRawCertData())), connection.Fingerprint.ToUpperInvariant().Replace(":", "")));
            await tls.AuthenticateAsClientAsync(new SslClientAuthenticationOptions
            {
                TargetHost = "RemoteDebugger",
                EnabledSslProtocols = SslProtocols.Tls12 | SslProtocols.Tls13,
                ClientCertificates = new X509CertificateCollection { controllerCertificate },
                LocalCertificateSelectionCallback = (_, _, _, _, _) => controllerCertificate,
                AllowRenegotiation = false
            }, ct).ConfigureAwait(false);
#endif
            if (transport is WebSocketStream relay) relay.EnableWriteBuffering();
            await access.RequireAsync(controllerRoot, connection.Fingerprint, ct).ConfigureAwait(false);
            new UpdateAdminStore(controllerRoot).WatchAuthority(tls, access, connection.Fingerprint);
            return tls;
        }
        catch
        {
            if (tls != null) await tls.DisposeAsync().ConfigureAwait(false);
            else await transport.DisposeAsync().ConfigureAwait(false);
            throw;
        }
    }
    private sealed class PersistentChannel(Stream stream, string token, string binarySha256, string openOperation, long generation = 0) : IAsyncDisposable
    {
        internal long Generation { get; } = generation;
        public string Id { get; } = Guid.NewGuid().ToString("N");
        private readonly Stream stream = stream;
        private readonly string token = token;
        private readonly string binarySha256 = binarySha256;
        private readonly string openOperation = openOperation;
        private int disposed;
        public bool SupportsBinaryChunks { get; private set; }
        public bool SupportsInputBatches { get; private set; }
        private Task readTail = Task.CompletedTask;
        public async Task<JsonElement> OpenAsync(CancellationToken ct, int seconds)
        {
            object args = openOperation == "session.heartbeat" ? new { keepAlive = true } : new { };
            var data = RemoteClient.Require(await SendAsync(openOperation, args, ct, seconds).ConfigureAwait(false));
            SupportsBinaryChunks = data.TryGetProperty("binaryChunks", out var supported) && supported.ValueKind == JsonValueKind.True;
            SupportsInputBatches = data.TryGetProperty("inputBatches", out var batches) && batches.ValueKind == JsonValueKind.True;
            return data;
        }
        public async Task<Reply> CallAsync(string operation, object? args, CancellationToken ct, int seconds, ReadOnlyMemory<byte> binaryChunk = default)
            => await SendAsync(operation, args is JsonElement e ? e : Json.Element(args ?? new { }), ct, seconds, binaryChunk).ConfigureAwait(false);
        // Writes are serialized by inputGate; replies remain in order while up to four
        // requests are in flight. A failed read poisons this channel, never replaying input.
        public async Task<Task<Reply>> BeginCallAsync(string operation, object? args, CancellationToken ct, int seconds, bool signInDesktop)
        {
            ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
            ct.ThrowIfCancellationRequested();
            if (readTail.IsFaulted || readTail.IsCanceled) await readTail.ConfigureAwait(false);
            var request = new Request(Guid.NewGuid().ToString(), token, operation, args is JsonElement e ? e : Json.Element(args ?? new { }),
                seconds, binarySha256, SignInDesktop: signInDesktop, DesktopGeneration: Generation);
            WanLatency.Input("input", request.Args);
            await Wire.WriteAsync(stream, request, ct).ConfigureAwait(false);
            var reply = ReadReplyAsync(readTail, request.Id, ct);
            readTail = reply;
            return reply;
        }
        private async Task<Reply> ReadReplyAsync(Task previous, string id, CancellationToken ct)
        {
            await previous.ConfigureAwait(false);
            var reply = await Wire.ReadAsync<Reply>(stream, ct).ConfigureAwait(false);
#if RD_NATIVE_DESKTOP
            NativeRpc.Validate(id, reply);
#else
            if (reply.Id != id) throw new InvalidDataException("Reply did not match its request.");
#endif
            return reply;
        }
        private async Task<Reply> SendAsync(string operation, object? args, CancellationToken ct, int seconds, ReadOnlyMemory<byte> binaryChunk = default)
        {
            ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
            var request = new Request(Guid.NewGuid().ToString(), token, operation, args is JsonElement e ? e : Json.Element(args ?? new { }), seconds, binarySha256, DesktopGeneration: Generation);
            await Wire.WriteAsync(stream, request, ct).ConfigureAwait(false);
            if (!binaryChunk.IsEmpty) { await stream.WriteAsync(binaryChunk, ct).ConfigureAwait(false); await stream.FlushAsync(ct).ConfigureAwait(false); }
            return await ReadReplyAsync(Task.CompletedTask, request.Id, ct).ConfigureAwait(false);
        }
        public async ValueTask DisposeAsync()
        {
            if (Interlocked.Exchange(ref disposed, 1) != 0) return;
            await stream.DisposeAsync().ConfigureAwait(false);
        }
    }
#if !RD_NATIVE_DESKTOP
    public async Task StreamAsync(Func<ScreenFrame, Task> present, int fps = StreamPolicy.MaximumFps, int monitor = 0, int seconds = 300, CancellationToken ct = default)
    {
        await LatestFrameStream.RunAsync<ScreenFrame>(
            (publish, receiveToken) => ReceiveFramesAsync(publish, fps, monitor, seconds, receiveToken), present, ct);
    }

#endif
    internal async Task StreamAdaptiveAsync(Func<DecodedStreamFrame, Task> present, Action<string, string?>? codecChanged, int fps = StreamPolicy.MaximumFps,
        int monitor = 0, int seconds = 300, CancellationToken ct = default, bool relayEconomy = false, Action? desktopSwitching = null)
    {
        await LatestFrameStream.RunAsync<DecodedStreamFrame>(
            (publish, receiveToken) => ReceiveAdaptiveFramesAsync(publish, codecChanged, fps, monitor, seconds, receiveToken, relayEconomy, desktopSwitching), present, ct);
    }

#if RD_NATIVE_DESKTOP
    internal static bool AcknowledgeOnReceipt(bool android, string route, StreamPacket packet) =>
        NativeViewer.Acknowledge(android, route, packet);
#else
    private static bool WindowsStreamRoute(string route) => route is "Direct LAN" or "Direct WAN" or "Relay";

    internal static bool AcknowledgeOnReceipt(bool android, string route, StreamPacket packet) =>
        packet is { Kind: StreamPacketKind.H264 or StreamPacketKind.Jpeg, Sequence: >= 0, Payload.Length: > 0 } &&
        (android ? route == "Direct WAN" && packet.Kind == StreamPacketKind.H264 : WindowsStreamRoute(route));
#endif

    private async Task ReceiveAdaptiveFramesAsync(Action<DecodedStreamFrame> publish, Action<string, string?>? codecChanged, int fps, int monitor, int seconds,
        CancellationToken ct, bool relayEconomy, Action? desktopSwitching)
    {
        // First-use extraction must not consume the receiver's handshake timeout.
        bool h264 = await Task.Run(FfmpegRuntime.IsAvailable, ct);
        using var connecting = CancellationTokenSource.CreateLinkedTokenSource(ct); connecting.CancelAfter(TimeSpan.FromSeconds(30));
        string openedRoute = "";
        await using var tls = await OpenViewerTransportAsync(connecting.Token, route => openedRoute = route);
        ct.ThrowIfCancellationRequested();
        ScreenRoute = openedRoute;
        string transportId = Guid.NewGuid().ToString("N");
        while (true)
        {
            long desktop = DesktopGeneration;
#if RD_NATIVE_DESKTOP
            var (args, duration, liveDesktop, followDesktop, interactive) = NativeViewer.Request(openedRoute,
                Connection.IsAndroid, FollowsDesktop, desktopSwitching != null, relayEconomy, h264, fps, monitor, seconds);
#else
            bool economy = relayEconomy && openedRoute == "Relay";
            bool liveDesktop = !Connection.IsAndroid && WindowsStreamRoute(openedRoute);
            var settings = StreamPolicy.ViewingSettings(economy);
            int requestedFps = Math.Min(fps, settings.Fps);
            bool interactive = requestedFps >= StreamPolicy.MaximumFps && (liveDesktop || openedRoute == "Direct WAN");
            bool followDesktop = liveDesktop && FollowsDesktop && desktopSwitching != null;
            int duration = StreamPolicy.StreamSeconds(seconds, liveDesktop);
            var args = Json.Element(new
            {
                codec = "auto", h264, fps = requestedFps, monitor, followDesktop, retryDesktopStart = followDesktop,
                serviceVideo = followDesktop, transitionVideo = followDesktop, desktopPause = liveDesktop && desktopSwitching != null,
                interactiveFps = interactive ? StreamPolicy.InteractiveFps : 0,
                maxWidth = settings.MaxWidth, quality = settings.Quality, relayEconomy = economy, streamIdle = liveDesktop,
                jpegRegions = liveDesktop && interactive
            });
#endif
            await Wire.WriteAsync(tls, new Request(transportId, Connection.Token, "screen.stream", args, duration,
                controllerBinarySha256, DesktopGeneration: desktop), ct);
            await ReadAdaptiveDesktopAsync(tls, transportId, openedRoute, desktop, liveDesktop, interactive, publish, codecChanged, desktopSwitching, ct);
            ct.ThrowIfCancellationRequested();
            if (!followDesktop) return;
            await WaitForDesktopAsync(desktop, ct);
            monitor = 0;
        }
    }

    private async Task ReadAdaptiveDesktopAsync(Stream tls, string transportId, string openedRoute, long desktop, bool liveDesktop,
        bool interactive, Action<DecodedStreamFrame> publish, Action<string, string?>? codecChanged, Action? desktopSwitching, CancellationToken ct)
    {
        var start = await Wire.ReadAsync<Reply>(tls, ct);
        if (start is { Ok: false, KeepAlive: true, Error: "session_changed" } && liveDesktop && FollowsDesktop && desktopSwitching != null)
        {
            SignalDesktopChange();
            desktopSwitching();
            return;
        }
        Require(start);
        if (start.Data.Str("type") != "stream_started") throw new InvalidDataException("Missing stream negotiation.");
        ScreenTransportId = transportId;
        bool serviceVideo = liveDesktop && FollowsDesktop && desktopSwitching != null &&
            start.Data.TryGetProperty("serviceVideo", out var continuous) && continuous.ValueKind == JsonValueKind.True;
        if (serviceVideo)
        {
            desktop = start.Data.Long("desktopGeneration");
            if (desktop <= 0) throw new InvalidDataException("Missing desktop generation.");
            ObserveVideoStart(start.Data, desktop);
            if (desktop != DesktopGeneration || !DesktopReady) SignalDesktopChange();
        }
        else ScreenSwitchingDesktop = false;
        StreamNegotiation = start.Data.Clone();
        bool idleNotices = liveDesktop && start.Data.TryGetProperty("streamIdle", out var idle) && idle.ValueKind == JsonValueKind.True;
        using var videoDeadline = idleNotices ? CancellationTokenSource.CreateLinkedTokenSource(ct) : null;
        bool signedOut = start.Data.TryGetProperty("signedOut", out var signedOutValue) && signedOutValue.ValueKind == JsonValueKind.True;
        if (!serviceVideo && signedOut && desktop == DesktopGeneration) SignInDesktopInput = true;
        string codec = start.Data.Str("codec", "jpeg");
        var geometry = start.Data.TryGetProperty("geometry", out var geometryValue) ? geometryValue.Deserialize<DesktopGeometry>(Json.Options) : null;
        if (geometry == null) throw new InvalidDataException("Missing stream geometry.");
        codecChanged?.Invoke(codec, start.Data.Str("reason"));
        using var bitmapPool = new BitmapPool();
        bool regions = liveDesktop && interactive && start.Data.TryGetProperty("jpegRegions", out var regional) && regional.ValueKind == JsonValueKind.True;
        var decoder = new VideoDecoder(codec == "h264", regions, bitmapPool);
        // A static desktop may only send one frame. Keep the latest candidate until
        // its heartbeat arrives, without holding up ACKs or a subsequent switch.
        DecodedStreamFrame? pending = null;
        bool betweenSources = false;
        DesktopGeometry? previewGeometry = null;
        object? window = null;
        WindowsPreview? previewSource = null;
        long lastSequence = -1;
        Task? PublishWhenReady()
        {
            if (pending == null) return null;
            lock (desktopGate)
            {
                if (pending.DesktopGeneration > DesktopGeneration || pending.DesktopGeneration == DesktopGeneration && !DesktopReady)
                    return (desktopObserved ??= new(TaskCreationOptions.RunContinuationsAsynchronously)).Task;
                if (pending.DesktopGeneration == DesktopGeneration && SignInDesktopInput == pending.SignedOut && !ct.IsCancellationRequested)
                {
                    UserDesktopPaused = false;
                    ScreenSwitchingDesktop = false;
                    if (videoStart is { Timing.ReleasedMs: null } ready && ready.Timing.Generation == pending.DesktopGeneration)
                        videoStart = ready with { Timing = ready.Timing with { ReleasedMs = Environment.TickCount64 - ready.ReceivedAt } };
                    publish(pending);
                }
                else pending.Dispose();
                pending = null;
                return null;
            }
        }
        try
        {
            while (!ct.IsCancellationRequested)
            {
                // Idle senders check in every two seconds, except during Windows sign-in and handoff.
                videoDeadline?.CancelAfter(signedOut ? Timeout.InfiniteTimeSpan : TimeSpan.FromSeconds(8));
                var read = ReceiverWire.ReadStreamPacketAsync(tls, videoDeadline?.Token ?? ct);
                while (!read.IsCompleted && PublishWhenReady() is { } observed)
                    await Task.WhenAny(read, observed).ConfigureAwait(false);
                var packet = await read;
                long receivedAt = Environment.TickCount64;
                if (packet.Kind == StreamPacketKind.Control)
                {
                    var control = JsonSerializer.Deserialize<JsonElement>(packet.Payload, Json.Options);
                    string type = control.Str("type");
                    if (type == "session_ended")
                    {
                        CheckShutdown(control);
                        throw new RemoteOperationException("session_ended", "The remote support session ended.");
                    }
                    if (type == "stream_idle" && idleNotices)
                    {
                        if (!signedOut && !betweenSources && !UserDesktopPaused && desktopSwitching != null &&
                            control.TryGetProperty("desktopUnavailable", out var paused) && paused.ValueKind == JsonValueKind.True)
                        {
                            pending?.Dispose(); pending = null;
                            UserDesktopPaused = true;
                            InputEpoch = new(); // The same login can return without a generation change.
                            desktopSwitching();
                        }
                        if (signedOut && serviceVideo && !betweenSources && control.Long("desktopGeneration") == desktop &&
                            videoStart is { } startInfo && startInfo.Timing.Generation == desktop && control.TryGetProperty("repaint", out var detail))
                        {
                            try { videoStart = startInfo with { Timing = startInfo.Timing with { Repaint = detail.Deserialize<LockRepaintTiming>(Json.Options) } }; }
                            catch (JsonException) { } // An optional measurement cannot block a live repaint.
                        }
                        await Wire.WriteAsync(tls, new { sequence = -1 }, ct);
                        continue;
                    }
                    if (type == "desktop_switching")
                    {
                        UserDesktopPaused = false;
                        pending?.Dispose(); pending = null;
                        TransitionSource = previewSource = null;
                        previewGeometry = null;
                        if (serviceVideo && !betweenSources) TransitionWindow = window = new object();
                        betweenSources = serviceVideo;
                        SignalDesktopChange();
                        desktopSwitching?.Invoke();
                        await Wire.WriteAsync(tls, new { sequence = -1 }, ct);
                        if (control.TryGetProperty("followDesktop", out var follow) && follow.ValueKind == JsonValueKind.True) return;
                        continue;
                    }
                    if (type == "transition_video")
                    {
                        if (!betweenSources || !ScreenSwitchingDesktop || !FollowsDesktop || previewSource != null)
                            throw new InvalidDataException("Unexpected transition video.");
                        previewGeometry = control.GetProperty("geometry").Deserialize<DesktopGeometry>(Json.Options)
                            ?? throw new InvalidDataException("Missing transition geometry.");
                        TransitionSource = previewSource = new WindowsPreview(window!, control.Str("windowsProgress"));
                        await Wire.WriteAsync(tls, new { sequence = -1 }, ct);
                        continue;
                    }
                    if (type is "codec_changed" or "stream_geometry")
                    {
                        bool replacement = type == "stream_geometry" && serviceVideo &&
                            control.TryGetProperty("serviceVideo", out var source) && source.ValueKind == JsonValueKind.True;
                        if (betweenSources && !replacement) throw new InvalidDataException("Missing replacement source.");
                        if (replacement)
                        {
                            betweenSources = false;
                            TransitionSource = previewSource = null;
                            previewGeometry = null;
                        }
                        if (type == "stream_geometry")
                        {
                            pending?.Dispose(); pending = null;
                            geometry = control.GetProperty("geometry").Deserialize<DesktopGeometry>(Json.Options)
                                ?? throw new InvalidDataException("Missing replacement desktop geometry.");
                            signedOut = control.GetProperty("signedOut").GetBoolean();
                            if (replacement)
                            {
                                desktop = control.Long("desktopGeneration");
                                if (desktop <= 0) throw new InvalidDataException("Missing desktop generation.");
                                ObserveVideoStart(control, desktop);
                                regions = interactive && control.TryGetProperty("jpegRegions", out var patches) && patches.ValueKind == JsonValueKind.True;
                            }
                        }
                        codec = control.Str("codec", "jpeg");
                        decoder.Dispose();
                        decoder = new VideoDecoder(codec == "h264", regions, bitmapPool);
                        codecChanged?.Invoke(codec, control.Str("reason"));
                        await Wire.WriteAsync(tls, new { sequence = -1 }, ct);
                        if (replacement && (desktop != DesktopGeneration || !DesktopReady)) SignalDesktopChange();
                        continue;
                    }
                    if (type == "stream_error") throw new IOException(control.Str("message", "Remote stream failed."));
                    throw new InvalidDataException("Unknown adaptive stream control packet.");
                }

                if (packet.Sequence < 0 || packet.Payload.Length == 0)
                    throw new InvalidDataException("Invalid adaptive stream frame.");
                if (betweenSources && (previewSource == null || !ScreenSwitchingDesktop || packet.Kind != StreamPacketKind.Jpeg ||
                    packet.Sequence <= lastSequence)) throw new InvalidDataException("Invalid transition frame.");
                lastSequence = packet.Sequence;
                if (packet.Kind == StreamPacketKind.H264 && codec != "h264")
                    throw new InvalidDataException("H.264 packet received without a decoder.");
                WanLatency.Frame("receive", packet.Sequence, packet.CapturedUtc);
                // Free a send slot before conversion. The next read still waits for decode.
                bool acknowledged = AcknowledgeOnReceipt(Connection.IsAndroid, openedRoute, packet);
                if (acknowledged) await Wire.WriteAsync(tls, new { sequence = packet.Sequence }, ct);
                Bitmap? image = null;
                try
                {
                    WanLatency.Frame("decodeStart", packet.Sequence, packet.CapturedUtc);
                    // Sign-in previews must never replace a live stream's patch baseline.
                    image = betweenSources ? VideoDecoder.DecodeJpeg(packet.Payload, bitmapPool) : decoder.Decode(packet.Kind, packet.Payload);
                    WanLatency.Frame("decode", packet.Sequence, packet.CapturedUtc);
                    if (betweenSources && image != null)
                    {
                        if (FollowsDesktop && !ct.IsCancellationRequested && Environment.TickCount64 - receivedAt < 500)
                        {
                            publish(new DecodedStreamFrame(packet.Sequence, packet.CapturedUtc, previewGeometry!, "jpeg", image,
                                packet.CaptureEncodeMs, packet.Payload.Length, bitmapPool)
                                { SignedOut = true, TransitionSource = previewSource, ReceivedAt = receivedAt });
                            image = null;
                        }
                        continue;
                    }
                    if (image != null)
                    {
                        if (packet.Sequence == 0 && WanLatency.Enabled)
                        {
                            WanLatency.Frame("videoWidth", image.Width, packet.CapturedUtc);
                            WanLatency.Frame("videoHeight", image.Height, packet.CapturedUtc);
                            if (start.Data.Str("capture") is "DXGI" or "WGC" or "GDI")
                                WanLatency.Frame(start.Data.Str("capture"), 0, packet.CapturedUtc);
                        }
                        var decoded = new DecodedStreamFrame(packet.Sequence, packet.CapturedUtc, geometry, codec, image, packet.CaptureEncodeMs,
                            packet.Payload.Length, bitmapPool) { SignedOut = signedOut, DesktopGeneration = desktop };
                        image = null;
                        if (serviceVideo)
                        {
                            if (videoStart is { Timing.PacketMs: null } first && first.Timing.Generation == desktop)
                                videoStart = first with { Timing = first.Timing with { PacketMs = receivedAt - first.ReceivedAt,
                                    DecodedMs = Environment.TickCount64 - first.ReceivedAt, FirstBytes = packet.Payload.Length } };
                            pending?.Dispose();
                            pending = decoded;
                            _ = PublishWhenReady();
                        }
                        else { UserDesktopPaused = false; publish(decoded); }
                    }
                    if (!acknowledged) await Wire.WriteAsync(tls, new { sequence = packet.Sequence }, ct);
                }
                finally { if (image != null) bitmapPool.Return(image); }
            }
        }
        finally
        {
            if (window != null) Interlocked.CompareExchange(ref TransitionWindow, null, window);
            if (previewSource != null) Interlocked.CompareExchange(ref TransitionSource, null, previewSource);
            pending?.Dispose(); decoder.Dispose();
        }
    }

#if !RD_NATIVE_DESKTOP
    internal async Task ReceiveFramesAsync(Action<ScreenFrame> publish, int fps, int monitor, int seconds, CancellationToken ct)
    {
        using var connecting = CancellationTokenSource.CreateLinkedTokenSource(ct); connecting.CancelAfter(TimeSpan.FromSeconds(30));
        await using var tls = await OpenTransportAsync(connecting.Token);
        await Wire.WriteAsync(tls, new Request(Guid.NewGuid().ToString(), Connection.Token, "screen.stream", Json.Element(new { fps, monitor, maxWidth = 1920, quality = 65 }), seconds, controllerBinarySha256, DesktopGeneration: DesktopGeneration), ct);
        while (!ct.IsCancellationRequested)
        {
            var reply = await Wire.ReadAsync<Reply>(tls, ct); Require(reply);
            var frame = reply.Data.Deserialize<ScreenFrame>(Json.Options) ?? throw new IOException("Missing frame.");
            publish(frame); await Wire.WriteAsync(tls, new { sequence = frame.Sequence }, ct);
        }
    }
#endif
    public static JsonElement Require(Reply reply) => reply.Ok ? reply.Data : throw new RemoteOperationException(reply.Error ?? "operation_failed", reply.Message ?? "Remote operation failed.");
    private sealed record UploadState(string Transfer, string Sha256, long Size, string Path, bool Overwrite = true);
    public async Task<JsonElement> UploadAsync(string file, string relativePath, CancellationToken ct = default, IProgress<FileTransferProgress>? progress = null, bool overwrite = true)
    {
        long generation = DesktopGeneration;
#if RD_NATIVE_DESKTOP
        await using var input = NativeTransfer.OpenSource(file);
        if (!NativeTransfer.ValidSize(input.Length)) throw new IOException("Invalid upload size.");
        string hash = await NativeTransfer.HashAsync(input, ct);
#else
        await using var input = File.OpenRead(file); string hash = Convert.ToHexString(await SHA256.HashDataAsync(input, ct));
#endif
        string resume = Path.Combine(Vault.DefaultRoot, "uploads", Safety.Hash(Connection.Fingerprint + "|" + relativePath) + ".state");
        UploadState? state = File.Exists(resume) ? JsonSerializer.Deserialize<UploadState>(Vault.Read(resume), Json.Options) : null;
        if (state != null && (state.Sha256 != hash || state.Size != input.Length || state.Path != relativePath || state.Overwrite != overwrite))
        { File.Delete(resume); state = null; }
        if (state != null)
        {
            var status = await CallAsync("upload.status", new { transfer = state.Transfer }, ct);
            if (!status.Ok)
            {
                var target = await CallAsync("file.info", new { path = relativePath }, ct);
                if (target.Ok && target.Data.Str("sha256") == hash && target.Data.Long("size") == input.Length) { File.Delete(resume); return target.Data; }
                state = null;
            }
        }
        if (state == null)
        {
            state = new UploadState(Guid.NewGuid().ToString("N"), hash, input.Length, relativePath, overwrite); Vault.Save(resume, JsonSerializer.SerializeToUtf8Bytes(state, Json.Options));
            Require(await CallAsync("upload.begin", new { transfer = state.Transfer, path = relativePath, size = input.Length, sha256 = hash, overwrite }, ct));
        }
        await using var channel = await OpenTransportAsync(ct);
        var request = new Request(Guid.NewGuid().ToString(), Connection.Token, "file.upload", Json.Element(new { transfer = state.Transfer }), 300, controllerBinarySha256, DesktopGeneration: generation);
        await Wire.WriteAsync(channel, request, ct);
        var ready = Require(await Wire.ReadAsync<Reply>(channel, ct));
        long offset = ready.Long("offset");
#if RD_NATIVE_DESKTOP
        if (ready.Long("size", -1) != input.Length || !NativeTransfer.ValidSize(input.Length, offset)) throw new IOException("Invalid upload resume offset.");
#else
        if (ready.Long("size") != input.Length || offset < 0 || offset > input.Length) throw new IOException("Invalid upload resume offset.");
#endif
        input.Position = offset;
        progress?.Report(new(offset, input.Length, 0));
        await BulkTransfer.SendAsync(input, channel, offset, input.Length, value => progress?.Report(new(value, input.Length, value - offset)), ct);
        var committed = Require(await Wire.ReadAsync<Reply>(channel, ct));
        if (!Safety.Equal(committed.Str("sha256"), hash) || committed.Long("size") != input.Length) throw new IOException("Upload verification failed.");
        File.Delete(resume); return committed;
    }
    public async Task<VerifiedDownload> DownloadAsync(string remote, string local, CancellationToken ct = default, IProgress<FileTransferProgress>? progress = null, bool overwrite = true)
    {
        long generation = DesktopGeneration;
        string temp = local + ".rd-" + Safety.Hash(Connection.Fingerprint + "|" + remote)[..16] + ".partial";
        string metadata = temp + ".sha256";
        if (new FileInfo(temp).LinkTarget != null || new FileInfo(metadata).LinkTarget != null)
            throw new IOException("Download temporary files cannot be links.");
        string hash = File.Exists(metadata) ? await File.ReadAllTextAsync(metadata, ct) : "";
        long offset = File.Exists(temp) && hash.Length == 64 ? new FileInfo(temp).Length : 0;
        await using var channel = await OpenTransportAsync(ct);
        var request = new Request(Guid.NewGuid().ToString(), Connection.Token, "file.download", Json.Element(new { path = remote, offset, sha256 = hash }), 300, controllerBinarySha256, DesktopGeneration: generation);
        await Wire.WriteAsync(channel, request, ct);
        var info = Require(await Wire.ReadAsync<Reply>(channel, ct));
#if RD_NATIVE_DESKTOP
        long length = info.Long("size", -1);
        offset = NativeTransfer.DownloadOffset(offset, info.Long("offset", -1), length, hash, info.Str("sha256"));
        hash = info.Str("sha256");
        await using (var output = new FileStream(temp, FileMode.OpenOrCreate, FileAccess.Write, FileShare.None, NativeTransfer.FileBufferSize, FileOptions.Asynchronous))
#else
        long length = info.Long("size"); offset = info.Long("offset"); hash = info.Str("sha256");
        if (!PairingExchange.ValidHash(hash) || offset < 0 || offset > length) throw new IOException("Invalid download metadata.");
        await using (var output = new FileStream(temp, FileMode.OpenOrCreate, FileAccess.Write, FileShare.None, BulkTransfer.ChunkSize, FileOptions.Asynchronous))
#endif
        {
            output.SetLength(offset); output.Position = offset;
            await File.WriteAllTextAsync(metadata, hash, ct);
            progress?.Report(new(offset, length, 0));
            await BulkTransfer.ReceiveAsync(channel, output, offset, length, value => progress?.Report(new(value, length, value - offset)), ct);
        }
#if RD_NATIVE_DESKTOP
        var completed = Require(await Wire.ReadAsync<Reply>(channel, ct));
        await using (var verify = NativeTransfer.OpenSource(temp))
            if (!completed.TryGetProperty("verified", out var verified) || verified.ValueKind != JsonValueKind.True ||
                completed.Str("sha256") != hash || verify.Length != length || !Safety.Equal(await NativeTransfer.HashAsync(verify, ct), hash))
#else
        Require(await Wire.ReadAsync<Reply>(channel, ct));
        await using (var verify = File.OpenRead(temp))
            if (!Safety.Equal(Convert.ToHexString(await SHA256.HashDataAsync(verify, ct)), hash))
#endif
            { File.Delete(metadata); throw new IOException("Download hash mismatch; retry to restart the transfer."); }
        ct.ThrowIfCancellationRequested();
        File.Move(temp, local, overwrite); File.Delete(metadata);
        return new VerifiedDownload(local, length, hash);
    }
}

public sealed record FileTransferProgress(long TransferredBytes, long TotalBytes, long BytesThisAttempt = 0);
public sealed record VerifiedDownload(string File, long Size, string Sha256);
