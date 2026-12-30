using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;
using Roster = System.Collections.Generic.Dictionary<string, RemoteDebugger.ControllerRoster.Row>;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    internal sealed record FleetDevice(Peer Peer, string Version = "", string Sha256 = "", bool Online = false,
        string State = "unknown", int Percent = 0, string Detail = "")
    {
        public DirectEndpoint? DirectAddress { get; init; }
        public string VerifiedUpdateSha256 { get; init; } = "";
        public bool IndependentUpdater { get; init; }
        internal bool SignInReady { get; init; }
        public DateTimeOffset? LastSeenUtc { get; init; }
        public DateTimeOffset? LastConnectionUtc { get; init; }
        public string LastRoute { get; init; } = "";
        [System.Text.Json.Serialization.JsonIgnore(Condition = System.Text.Json.Serialization.JsonIgnoreCondition.WhenWritingDefault)]
        public bool Removed { get; init; }
        internal DirectEndpoint? KnownDirectAddress => DirectAddress ?? AddressOf(Peer);
        private static DirectEndpoint? AddressOf(Peer peer) => peer.Host.Length > 0 && !InternetSettings.IsSupportId(peer.Host)
            ? new(peer.Host, peer.Port) : null;
        internal FleetDevice Observe(Peer peer) => this with
        { Peer = peer, DirectAddress = AddressOf(peer) ?? KnownDirectAddress, LastSeenUtc = DateTimeOffset.UtcNow };
        internal FleetDevice Connected(DateTimeOffset now, string route, bool first) => this with
        {
            Online = true, SignInReady = false, State = Online ? State : Peer.IsAndroid ? "phone" : "current",
            LastSeenUtc = now, LastConnectionUtc = first ? now : LastConnectionUtc,
            LastRoute = route.Length > 0 ? route : LastRoute
        };
        internal bool CanUseDirectUpdates => !IndependentUpdater && Peer.HasEndpoint && !Peer.IsAndroid && PairingExchange.ValidHash(Peer.Fingerprint);
        internal bool CanUpdateManually => Online && !Peer.IsAndroid && State is "available" or "legacy" or "failed" or "published" or "pending";
        internal bool NeedsDirectUpdate(string controllerSha256, DirectEndpoint? wan) => CanUseDirectUpdates
            && (wan != null || KnownDirectAddress != null) && !Safety.Equal(VerifiedUpdateSha256, controllerSha256);
        internal Peer DirectPeer => KnownDirectAddress is { } address ? Peer with { Host = address.Host, Port = address.Port } : Peer;
    }
    private readonly Dictionary<string, FleetDevice> fleet = new(StringComparer.OrdinalIgnoreCase);
    private readonly FleetComputerStore computerStore;
    private int rosterRevision;
    private string? localReceiverFingerprint;
    private DateTimeOffset? lastContactSave;
    private readonly Dictionary<string, UpdateProgressTracker> fleetProgress = new(StringComparer.OrdinalIgnoreCase);
    private readonly Forms.Button updateAllDevices = Button(() => UiText.UpdateAllDevices, "updateAllDevices", 178, primary: true);
    private CancellationTokenSource? fleetLifetime;
    private Task fleetUpdateTask = Task.CompletedTask;
    private bool fleetRefreshing;
    private bool isUpdateAdmin;
    private Task<ExecutableSnapshot>? controllerSnapshot;
    private bool FleetBusy => fleetLifetime != null;
    private static string DeviceKey(Peer peer) => FleetComputerStore.Key(peer);
    private bool NewerDeviceKnown => controllerSnapshot is { IsCompletedSuccessfully: true } &&
        fleet.Values.Any(d => d.Version.Length > 0 && Version.TryParse(d.Version, out var version) &&
            version > UpdatePolicy.ReleaseVersion(controllerSnapshot.Result.FileVersion));

    private void InitializeFleet()
    {
        localReceiverFingerprint ??= AgentServer.StoredFingerprint(root);
        try
        {
            foreach (var device in computerStore.Load())
                if (!PeerDiscovery.IsLocalPeer(device.Peer, null, localReceiverFingerprint))
                    fleet[DeviceKey(device.Peer)] = device with { Online = false, State = "offline", Percent = 0, Detail = "" };
        }
        catch (Exception ex) when (ex is IOException or System.Security.Cryptography.CryptographicException or JsonException) { }
        LoadUpdateTimings();
        directUpdateTimer.Tick += async (_, _) => await RunDirectUpdatesAsync();
        updateAllDevices.Click += async (_, _) =>
        {
            try { if (FleetBusy) fleetLifetime?.Cancel(); else await (fleetUpdateTask = UpdateAllDevicesAsync()); }
            catch (Exception) { discoveryState.SetText(() => UiText.UpdateIncomplete); RefreshControllerControls(); }
        };
        peers.OwnerDraw = true;
        peers.DrawColumnHeader += DrawComputerHeader;
        peers.DrawSubItem += DrawComputerCell;
        RenderPeers();
    }

    private void ObserveFleet()
    {
        fleetProgress.Clear();
        if (localReceiverFingerprint != null) fleet.Remove(localReceiverFingerprint);
        foreach (var key in fleet.Keys.ToArray()) fleet[key] = fleet[key] with { Online = false, State = "offline", Detail = "" };
        foreach (var peer in discoveredPeers)
        {
            string key = DeviceKey(peer);
            string state = peer.IsAndroid ? "phone" : isUpdateAdmin ? "checking" : "unknown";
            fleet[key] = (fleet.GetValueOrDefault(key) ?? new FleetDevice(peer)).Observe(peer)
                with { Online = true, State = state, Detail = "" };
        }
    }

    private async Task<Roster?> ExchangeRosterAsync(CancellationToken ct, string? remove = null)
    {
        try
        {
            return await Task.Run(() => ControllerRoster.ExchangeAsync(root, ct, remove), ct);
        }
        catch (Exception ex) when (ex is System.Net.Http.HttpRequestException or OperationCanceledException or IOException or
            UnauthorizedAccessException or System.Security.Cryptography.CryptographicException or JsonException or ArgumentException or InvalidOperationException)
        {
            ct.ThrowIfCancellationRequested();
            return null;
        }
    }

    private void ApplyRoster(Roster members, bool save = true)
    {
        RemoteClient.ForgetGrant(root, saved => saved.RelayUrl.Length != 0 && !members.ContainsKey(saved.Fingerprint));
        bool changed = ControllerRoster.Reconcile(fleet, members);
        changed |= computerStore.ClearLocalRemovals();
        if (!changed) return;
        rosterRevision++;
        fleetProgress.Clear();
        discoveredPeers.RemoveAll(peer => !fleet.ContainsKey(DeviceKey(peer)));
        if (client != null && !fleet.ContainsKey(client.Connection.Fingerprint)) client = null;
        if (selectedPeer != null)
        {
            if (!fleet.TryGetValue(DeviceKey(selectedPeer), out var selected)) ClearComputerSelection();
            else
            {
                selectedPeer = selected.Peer;
                selectedPeerName.SetText(DeviceDisplayName(selectedPeer));
                connectionState.SetText(SelectedConnectionHint);
            }
        }
        if (discoveryState.Text == UiText.NoInternetPcs && fleet.Count > 0) discoveryState.SetText("");
        if (!save) return;
        RenderPeers();
        computerStore.Save(fleet.Values);
    }

    private async Task<List<Peer>> CheckSavedRoutesAsync(IEnumerable<string> keys, Dictionary<string, JsonElement> inspections, CancellationToken ct)
    {
        var live = new List<Peer>();
        var devices = keys.Select(key => fleet.GetValueOrDefault(key)).OfType<FleetDevice>().ToArray();
        await RunFleetOperationsAsync(devices, async device =>
        {
            var peer = device.DirectPeer;
            if (!peer.HasEndpoint || (device.KnownDirectAddress == null && DeviceWanAddress.Load(root, peer.Fingerprint) == null)) return;
            try
            {
                var target = RemoteClient.ForDiscoveredPeer(peer, root, directOnly: true);
                if (peer.IsAndroid)
                {
                    await using var stream = await target.OpenTransportAsync(ct);
                }
                else
                    inspections[peer.Fingerprint] = await target.AdminRequestAsync("admin.inspect", ct, new { versionOnly = true });
                live.Add(peer);
            }
            catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or OperationCanceledException or
                UnauthorizedAccessException or InvalidOperationException or System.Net.Http.HttpRequestException) { }
        }, ct);
        return live;
    }

    private async Task<(List<Peer> Peers, bool UsedLanFallback, Roster? Members)> FindDevicesAsync(int milliseconds, CancellationToken ct,
        Dictionary<string, JsonElement>? inspections = null)
    {
        Task<List<Peer>> Lan(CancellationToken deadline) => Discovery.FindAsync(milliseconds, ct, root, deadline);
        Task<List<Peer>> Relay(CancellationToken token) => InternetSettings.Load(root)!.FindAsync(token, root);
        int revision = rosterRevision;
        Roster? members = null;
        PeerDiscoveryResult result;
        if (inspections != null)
        {
            members = await ExchangeRosterAsync(ct);
            // A missing roster is not an empty roster. Every saved route still requires live authorization.
            var keys = (members?.Keys.AsEnumerable() ?? fleet.Keys).ToArray();
            var direct = await CheckSavedRoutesAsync(keys, inspections, ct);
            result = await PeerDiscovery.FindKnownAsync(keys, direct, Lan, Relay, ct);
        }
        else
        {
            result = await PeerDiscovery.FindAsync(PrivateInternet, Lan, Relay, ct);
            if (managedRoster) members = await ExchangeRosterAsync(ct);
        }
        var live = result.Peers.Where(p =>
            !PeerDiscovery.IsLocalPeer(p, PrivateInternet ? agent?.Internet?.SupportId : null, localReceiverFingerprint) &&
            (InternetSettings.IsSupportId(p.Host) || IsRemotePeer(p))).ToList();
        if (!managedRoster)
            return (live.Where(p => !computerStore.IsRemoved(DeviceKey(p))).ToList(), result.UsedLanFallback, null);
        // A local command can complete after the UI has already applied a removal.
        if (revision != rosterRevision) members = null;
        return (ControllerRoster.Members(live, members, fleet), result.UsedLanFallback, members);
    }

    private void RecordSupportContact(RemoteClient target, string route)
    {
        string key = target.Connection.Fingerprint;
        if (!supportSession || !fleet.TryGetValue(key, out var device)) return;
        var now = DateTimeOffset.UtcNow;
        fleet[key] = device.Connected(now, route, lastContactSave == null);
        if (lastContactSave == null || now - lastContactSave >= TimeSpan.FromMinutes(5))
            SaveSupportHistory(now);
    }

    private void SaveSupportHistory(DateTimeOffset? checkpoint = null)
    {
        if (checkpoint == null && lastContactSave == null) return;
        lastContactSave = checkpoint;
        // A local history write must never interrupt a healthy support session.
        try { computerStore.Save(fleet.Values); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.Security.Cryptography.CryptographicException)
        { System.Diagnostics.Trace.WriteLine(ex.Message); }
    }

    private void RecordDevice(FleetDevice device, AgentUpdateProgress? update = null)
    {
        string key = DeviceKey(device.Peer);
        bool redrawOnly = fleet.TryGetValue(key, out var previous) && previous.State == device.State &&
            previous.Version == device.Version && previous.Peer.Name == device.Peer.Name &&
            UpdateProgressTracker.IsActiveStage(device.State);
        if (!fleetProgress.TryGetValue(key, out var progress) || device.State == "hashing" && progress.Stage != "hashing")
            fleetProgress[key] = progress = CreateUpdateProgress(key);
        progress.Report(device.State, update?.TransferredBytes ?? 0, update?.TotalBytes ?? 0);
        fleet[key] = device;
        if (!IsDisposed)
        {
            if (previous?.SignInReady != device.SignInReady && selectedPeer != null && DeviceKey(selectedPeer) == key &&
                !supportSession && !pairingBusy && !terminating)
                connectionState.SetText(SelectedConnectionHint);
            if (redrawOnly) peers.Invalidate();
            else RenderPeers();
        }
    }

    private void SaveFleet()
    {
        computerStore.Save(fleet.Values);
        SaveUpdateTimings();
        ScheduleDirectUpdates();
    }

    private string FleetState(FleetDevice device) => device.State switch
    {
        "phone" => UiText.Available,
        "current" => UiText.ClientUpToDate, "newer" or "conflict" => UiText.UpdateControllerFirst,
        "available" => UiText.UpdateAvailable, "offline" => UiText.DeviceOffline,
        "scheduled" => UiText.Get("UpdateScheduled"), "pending" => UiText.Get("ConnectionConfirmationPending"),
        "published" => UiText.Get("LatestPublished"),
        "legacy" => UiText.InitialUpdateRequired, "busy" => UiText.DeviceInUse,
        "failed" => UiText.UpdateIncomplete, "queued" => UiText.UpdateQueued,
        "preparing" => UiText.PreparingUpdate,
        "hashing" => UiText.PreparingUpdatePackage, "finalizing" => UiText.FinalizingUpdate,
        "transferring" => UiText.UpdatingDevice, "verifying" => UiText.TransferVerifying,
        "restarting" => UiText.TransferRestarting, "checking" => UiText.CheckingVersion,
        _ => UiText.AdminPcRequired
    };

    private RemoteClient FleetClient(Peer peer) => new(InternetSettings.Target(peer, root)) { AdminRoot = root };
    private bool IsActiveDevice(Peer peer) => supportSession && client != null && Safety.Equal(client.Connection.Fingerprint, peer.Fingerprint);
    private bool CanUpdateNow(FleetDevice device) => device.CanUpdateManually && !IsActiveDevice(device.Peer);

    internal static async Task RunFleetOperationsAsync<T>(IEnumerable<T> devices, Func<T, Task> operation, CancellationToken ct)
    {
        using var slots = new SemaphoreSlim(4);
        await Task.WhenAll(devices.Select(async device =>
        {
            await slots.WaitAsync(ct);
            try { ct.ThrowIfCancellationRequested(); await operation(device); }
            finally { slots.Release(); }
        }));
    }

    internal static bool IsSignInReady(string fingerprint, JsonElement inspected) =>
        AgentServer.ValidPrivateIdentity(fingerprint) && inspected.Str("fingerprint") == fingerprint &&
        inspected.Str("receiverMode") == "signedOut" &&
        inspected.TryGetProperty("busy", out var busy) && busy.ValueKind == JsonValueKind.False &&
        inspected.TryGetProperty("updating", out var updating) && updating.ValueKind == JsonValueKind.False;

    private async Task RefreshFleetVersionsAsync(CancellationToken ct, FleetDevice[]? directTargets = null,
        Dictionary<string, JsonElement>? inspections = null)
    {
        if (!PrivateInternet || !isUpdateAdmin || FleetBusy || fleetRefreshing) return;
        var targets = (directTargets ?? fleet.Values.Where(device => device.Online).ToArray()).Where(device => !device.Peer.IsAndroid).ToArray();
        if (targets.Length == 0) return;
        fleetRefreshing = true;
        foreach (var device in targets)
            RecordDevice(device with { State = "checking", Percent = 0, Detail = "" });
        RefreshControllerControls();
        try
        {
            var controller = await (controllerSnapshot ??= SupportPlatform.GetCurrentVersionAsync(CancellationToken.None)).WaitAsync(ct);
            var reports = new Lazy<Task<JsonElement>>(() => UpdaterEnrollment.StatusAsync(root, ct));
            // Share one LAN scan across failed saved routes. Successful direct probes never need a discovery ticket.
            var nearby = new Lazy<Task<List<Peer>>>(() => Discovery.FindAsync(1000, ct, root));
            Task<JsonElement> Inspect(Peer peer) => RemoteClient.ForDiscoveredPeer(peer, root, directOnly: directTargets != null)
                .AdminRequestAsync("admin.inspect", ct, new { versionOnly = true });
            await RunFleetOperationsAsync(targets, async device =>
            {
                ct.ThrowIfCancellationRequested();
                device = device with { SignInReady = false };
                try
                {
                    if (directTargets != null && IsActiveDevice(device.Peer))
                    { RecordDevice(fleet[DeviceKey(device.Peer)] with { State = "busy" }); return; }
                    JsonElement snapshot;
                    bool busy = false, reclaimable = false, canCheckNow = false;
                    if (IsActiveDevice(device.Peer)) snapshot = RemoteClient.Require(await client!.CallAsync("update.snapshot", new { versionOnly = true }, ct: ct, seconds: 15));
                    else
                    {
                        // Older clients ignore this optional flag and return their full snapshot.
                        JsonElement inspected;
                        if (directTargets != null)
                            (device, inspected) = await InspectDirectUpdateAsync(device, Inspect, nearby, ct);
                        else if (inspections == null || !inspections.TryGetValue(device.Peer.Fingerprint, out inspected))
                            inspected = await Inspect(device.Peer);
                        snapshot = inspected.GetProperty("snapshot"); busy = inspected.GetProperty("busy").GetBoolean();
                        device = device with { SignInReady = IsSignInReady(device.Peer.Fingerprint, inspected) };
                        canCheckNow = inspected.TryGetProperty("canCheckNow", out var check) && check.ValueKind == JsonValueKind.True;
                        if (inspected.TryGetProperty("updating", out var updating)) busy |= updating.GetBoolean();
                        reclaimable = inspected.TryGetProperty("reclaimable", out var recovery) && recovery.ValueKind == JsonValueKind.True;
                    }
                    ct.ThrowIfCancellationRequested();
                    var remote = snapshot.GetProperty("agent").Deserialize<ExecutableSnapshot>(Json.Options)!;
                    remote.Validate();
                    device = device with { LastSeenUtc = DateTimeOffset.UtcNow };
                    if (snapshot.TryGetProperty("platform", out var platformValue) &&
                        platformValue.Deserialize<SupportPlatformStatus>(Json.Options) is { Available: false } platform)
                    {
                        RecordDevice(device with { Version = remote.FileVersion ?? "", Sha256 = remote.Sha256,
                            State = "failed", Detail = platform.Message });
                        return;
                    }
                    RememberWakeAdapter(device.Peer, snapshot);
                    int comparison = UpdatePolicy.ReleaseVersion(remote.FileVersion).CompareTo(UpdatePolicy.ReleaseVersion(controller.FileVersion));
                    bool independent = snapshot.TryGetProperty("independentUpdater", out var managed) && managed.ValueKind == JsonValueKind.True;
                    bool same = Safety.Equal(remote.Sha256, controller.Sha256);
                    bool serviceCurrent = IsFleetServiceCurrent(snapshot, remote);
                    // The desktop user may lack read access to the service image. The updater verifies both files.
                    bool hiddenService = independent && !serviceCurrent && snapshot.GetProperty("serviceVersion").ValueKind == JsonValueKind.Null;
                    if (hiddenService && same && comparison == 0 && !busy && !reclaimable)
                        serviceCurrent = UpdaterConfirmsInstallation(await reports.Value, device.Peer.Fingerprint, controller);
                    string state = comparison > 0 ? "newer" : reclaimable ? (same ? "failed" : "available") : busy ? "busy" : same ? (serviceCurrent ? "current" : "failed") : comparison < 0 ? "available" : "conflict";
                    if (independent && !canCheckNow && state == "available") state = "scheduled";
                    RecordDevice(device with { Version = remote.FileVersion ?? "", Sha256 = remote.Sha256, State = state, Online = true,
                        IndependentUpdater = independent,
                        Detail = hiddenService && !busy && !reclaimable ? UiText.EnableSupportNotice : "",
                        VerifiedUpdateSha256 = state == "current" ? remote.Sha256 : "" });
                }
                catch (OperationCanceledException) when (ct.IsCancellationRequested) { throw; }
                catch (Exception) when (visibleListRefresh?.IsCancellationRequested == true) { throw; }
                catch (RemoteOperationException ex) when (ex.Code is "access_denied" or "unknown_operation")
                { RecordDevice(device with { State = "legacy" }); }
                catch (Exception ex) { RecordDevice(device with { State = "failed", Detail = FleetFailureDetail(ex) }); }
            }, ct);
            ct.ThrowIfCancellationRequested();
            SaveFleet();
        }
        finally
        {
            if (visibleListRefresh?.IsCancellationRequested != true)
                foreach (var device in fleet.Values.Where(d => d.State == "checking").ToArray())
                    RecordDevice(device with { State = "failed" });
            fleetRefreshing = false; RefreshControllerControls(); ScheduleDirectUpdates();
        }
    }

    private async Task UpdateAllDevicesAsync(FleetDevice[]? directTargets = null)
    {
        NativeStandby.RequireDistributableBuild();
        if (UpdateTrial.IsPending || !PrivateInternet || !isUpdateAdmin || FleetBusy || fleetRefreshing || pairingBusy || clientUpdateBusy || terminating || action != null) return;
        if (directTargets == null && NewerDeviceKnown)
        { discoveryState.SetText(() => UiText.UpdateControllerFirst); return; }
        var targets = directTargets == null ? fleet.Values.Where(CanUpdateNow).ToArray()
            : directTargets.Where(d => !d.IndependentUpdater && d.Online && d.State == "available" && !IsActiveDevice(d.Peer)).ToArray();
        if (targets.Length == 0) return;
        using var updating = new UpdateActivity();
        updating.Set(true);
        if (directTargets == null && !supportSession && (selectedPeer == null || !targets.Any(d => DeviceKey(d.Peer) == DeviceKey(selectedPeer))))
            SelectPeer(targets[0].Peer);
        using var lifetime = CancellationTokenSource.CreateLinkedTokenSource(directTargets != null ? directUpdateLifetime!.Token : CancellationToken.None);
        fleetLifetime = lifetime;
        foreach (var device in targets) RecordDevice(device with { State = "hashing", Detail = "", Percent = 0 });
        discoveryState.SetText(() => UiText.PreparingUpdate);
        RefreshControllerControls();
        try
        {
            // Only direct transfers need a pinned payload. Enrolled PCs fetch the signed feed themselves.
            using var payload = targets.All(d => d.IndependentUpdater) ? null :
                File.Open(Environment.ProcessPath!, FileMode.Open, FileAccess.Read, FileShare.Read);
            var controller = payload == null ? await SupportPlatform.GetCurrentVersionAsync(lifetime.Token) :
                await Task.Run(() => SupportPlatform.CaptureCurrentExecutableAsync(lifetime.Token), lifetime.Token);
            controllerSnapshot = Task.FromResult(controller);
            foreach (var device in targets) RecordDevice(device with { State = "queued", Detail = "", Percent = 0 });
            discoveryState.SetText(() => UiText.UpdatingDevice);
            await RunFleetOperationsAsync(targets, async initial =>
            {
                if (directTargets == null && NewerDeviceKnown) return;
                var device = initial with { State = "preparing", Detail = "", Percent = 0 }; RecordDevice(device);
                var target = RemoteClient.ForDiscoveredPeer(directTargets != null ? device.DirectPeer : device.Peer, root, directOnly: directTargets != null);
                bool acquired = false;
                bool updated = false;
                try
                {
                    if (initial.IndependentUpdater)
                    {
                        await CheckFeedNowAsync(target, device, controller, lifetime.Token);
                        return;
                    }
                    using var timeout = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
                    timeout.CancelAfter(TimeSpan.FromSeconds(SupportOperationTimeouts.ControllerSynchronizationSeconds));
                    if (initial.State == "legacy")
                    {
                        await target.PairAsync("", timeout.Token);
                    }
                    else await target.AdminRequestAsync("admin.connect", timeout.Token);
                    acquired = true;
                    var snapshot = RemoteClient.Require(await target.CallAsync("update.snapshot", ct: timeout.Token, seconds: 30));
                    var installed = snapshot.GetProperty("agent").Deserialize<ExecutableSnapshot>(Json.Options)!;
                    device = device with { Version = installed.FileVersion ?? "", Sha256 = installed.Sha256, LastSeenUtc = DateTimeOffset.UtcNow }; RecordDevice(device);
                    if (directTargets != null && AgentUpdateClient.AlreadyRolledBack(snapshot, controller))
                    {
                        RecordDevice(device with { State = "failed", Detail = "This release was rolled back. Retry manually or wait for the next release." });
                        return;
                    }
                    if (UpdatePolicy.ReleaseVersion(installed.FileVersion) > UpdatePolicy.ReleaseVersion(controller.FileVersion))
                    { RecordDevice(device with { State = "newer" }); return; }
                    bool receiving = true;
                    var progress = new Progress<AgentUpdateProgress>(value =>
                    {
                        if (!receiving || IsDisposed || value.Stage == "complete") return;
                        device = device with { State = value.Stage, Percent = value.TransferPercent,
                            Detail = value.Stage == "transferring"
                                ? FormatFleetBytes(value.TransferredBytes, value.TotalBytes) : "" };
                        RecordDevice(device, value);
                    });
                    try { await AgentUpdateClient.SynchronizeAgentAsync(target, controller, snapshot, timeout.Token, progress); }
                    finally { receiving = false; }
                    updated = true;
                    RecordDevice(device with { State = "finalizing", Percent = 0, Detail = "" });
                }
                catch (Exception ex)
                {
                    if (!lifetime.IsCancellationRequested) diagnostics.Record("fleet_update_failed",
                        new(device.Peer.Name, "controller", controller.FileVersion ?? "", Route: target.ActiveRoute),
                        (ex as RemoteOperationException)?.Code, ex, incident: true);
                    RecordDevice(device with { State = "failed", Detail = lifetime.IsCancellationRequested ? UiText.TransferPaused : FleetFailureDetail(ex) });
                }
                finally
                {
                    if (acquired)
                    {
                        using var release = new CancellationTokenSource(TimeSpan.FromSeconds(40));
                        try { await target.ReleaseUpdateAsync(release.Token); }
                        catch { try { await target.DisconnectAsync(release.Token); } catch { } }
                    }
                    if (updated) RecordDevice(device with { Version = controller.FileVersion ?? "", Sha256 = controller.Sha256,
                        VerifiedUpdateSha256 = controller.Sha256, State = "current", Percent = 100, Detail = "", LastSeenUtc = DateTimeOffset.UtcNow });
                    SaveFleet();
                }
            }, lifetime.Token);
        }
        catch (OperationCanceledException) when (lifetime.IsCancellationRequested) { }
        finally
        {
            foreach (var device in fleet.Values.Where(d => d.State is "queued" or "hashing").ToArray())
                RecordDevice(device with { State = "failed", Detail = lifetime.IsCancellationRequested ? UiText.TransferPaused :
                    NewerDeviceKnown ? UiText.UpdateControllerFirst : UiText.UpdateIncomplete });
            fleetLifetime = null;
            if (!IsDisposed) { RefreshControllerControls(); discoveryState.SetText(() => UiText.UpdateBatchFinished); ScheduleDirectUpdates(); }
        }
    }

    private async Task CheckFeedNowAsync(RemoteClient target, FleetDevice device, ExecutableSnapshot controller, CancellationToken ct)
    {
        async Task<JsonElement> ReportAsync() => (await UpdaterEnrollment.StatusAsync(root, ct)).EnumerateArray()
            .FirstOrDefault(row => Safety.Equal(row.Str("fingerprint"), device.Peer.Fingerprint));

        var previousReport = await ReportAsync();
        var ack = await target.AdminRequestAsync("admin.checkNow", ct, new { updater = previousReport.Str("updater") });
        if (!ack.TryGetProperty("requested", out var requested) || requested.ValueKind != JsonValueKind.True)
            throw new InvalidOperationException(UiText.UpdateIncomplete);
        await FollowFeedAsync(device, controller, previousReport, async () =>
        {
            await Task.Delay(TimeSpan.FromSeconds(3), ct);
            return await ReportAsync();
        }, RecordDevice, ct);
    }

    internal static async Task FollowFeedAsync(FleetDevice device, ExecutableSnapshot controller, JsonElement baseline,
        Func<Task<JsonElement>> poll, Action<FleetDevice, AgentUpdateProgress?> record, CancellationToken ct, TimeProvider? clock = null)
    {
        clock ??= TimeProvider.System;
        long lastActivity = clock.GetTimestamp();
        string receipt = baseline.Str("reportedUtc"), progress = baseline.Str("progressUtc");
        device = device with { State = "checking" };
        record(device, null);
        // The PC downloads independently. Silence or losing the status connection cannot prove installation failed.
        while (!ct.IsCancellationRequested && clock.GetElapsedTime(lastActivity) < TimeSpan.FromMinutes(30))
        {
            JsonElement report;
            try { report = await poll(); }
            catch (OperationCanceledException) when (ct.IsCancellationRequested) { break; }
            catch (Exception ex) when (ex is System.Net.Http.HttpRequestException or IOException or OperationCanceledException) { continue; }
            if (report.Str("updater") != baseline.Str("updater")) break;

            if (report.Str("reportedUtc") is { Length: > 0 } stamp && string.CompareOrdinal(stamp, receipt) > 0)
            {
                receipt = stamp;
                // From 1.1.1 a failed download reports the candidate hash before the service retries.
                // A failed swap or a report for the rolled-back version is a real installation failure.
                bool retry = device.State != "restarting" && report.Str("state") == "failed" &&
                    report.Str("sha256") == controller.Sha256 &&
                    Version.TryParse(report.Str("updaterVersion"), out var updater) && updater >= new Version(1, 1, 1);
                device = retry ? device with { State = "checking", Percent = 0, Detail = UiText.Get("UpdateRetrying") }
                    : ApplyUpdaterReport(device, controller, report);
                record(device, null);
                if (!retry && device.State != "restarting") return;
                if (!retry) lastActivity = clock.GetTimestamp();
            }
            // Chunk requests carry a separate timestamp. Never treat a transfer as an installation receipt.
            if (report.Str("progressUtc") is not { Length: > 0 } at || string.CompareOrdinal(at, progress) <= 0 ||
                report.Str("downloadSha256") != controller.Sha256 ||
                !report.TryGetProperty("downloadedBytes", out var value) || value.ValueKind != JsonValueKind.Number ||
                !value.TryGetInt64(out long bytes) || bytes < 0 || bytes >= controller.Size || bytes % Manifest.ChunkSize != 0) continue;
            progress = at;
            lastActivity = clock.GetTimestamp();
            var update = new AgentUpdateProgress("transferring", bytes, controller.Size);
            device = device with { State = update.Stage, Percent = update.TransferPercent, Detail = FormatFleetBytes(bytes, controller.Size) };
            record(device, update);
        }
        record(device with { State = "pending", Detail = "" }, null);
    }

    internal static FleetDevice ApplyUpdaterReport(FleetDevice device, ExecutableSnapshot controller, JsonElement report)
    {
        // Installing and failure reports can describe the candidate rather than the running files.
        device = device with { Percent = 0, Detail = "" };
        switch (report.Str("state"))
        {
            case "installing": return device with { State = "restarting" };
            case "deferred": return device with { State = "busy" };
            case "installed" or "ready" or "recovered": break;
            default: return device with { State = "failed", Detail = UiText.UpdateIncomplete };
        }
        string version = report.Str("version"), hash = report.Str("sha256");
        int comparison = UpdatePolicy.ReleaseVersion(version).CompareTo(UpdatePolicy.ReleaseVersion(controller.FileVersion));
        string state = comparison > 0 ? "newer" : comparison < 0 ? "published" :
            UpdatePolicy.FixedHexEquals(hash, controller.Sha256) ? "current" : "conflict";
        return device with { State = state, Version = version, Sha256 = hash, LastSeenUtc = DateTimeOffset.UtcNow,
            VerifiedUpdateSha256 = state == "current" ? hash : "", Percent = state == "current" ? 100 : 0 };
    }

    internal static bool UpdaterConfirmsInstallation(JsonElement reports, string fingerprint, ExecutableSnapshot release)
    {
        var report = reports.EnumerateArray().FirstOrDefault(row => Safety.Equal(row.Str("fingerprint"), fingerprint));
        return report.Str("state") is "installed" or "ready" && UpdatePolicy.FixedHexEquals(report.Str("sha256"), release.Sha256) &&
            UpdatePolicy.ReleaseVersion(report.Str("version")) == UpdatePolicy.ReleaseVersion(release.FileVersion);
    }

    internal static bool IsFleetServiceCurrent(JsonElement snapshot, ExecutableSnapshot agent) =>
        !snapshot.TryGetProperty("serviceVersion", out var version) || version.ValueKind == JsonValueKind.String &&
        UpdatePolicy.ReleaseVersion(version.GetString()).Equals(UpdatePolicy.ReleaseVersion(agent.FileVersion));

    internal static bool NeedsFleetProgressAnimation(string state) => UpdateProgressTracker.IsActiveStage(state);

    internal static string FormatFleetBytes(long transferred, long total) => total >= 1024 * 1024
        ? $"{transferred / 1048576d:F1}/{total / 1048576d:F1} MiB"
        : $"{transferred / 1024d:F0}/{total / 1024d:F0} KiB";

    internal static string FleetFailureDetail(Exception ex)
    {
        if (ex.GetBaseException() is OperationCanceledException or TimeoutException or System.Net.Sockets.SocketException)
            return UiText.Get("ConnectionNoReply");
        string message = ex.GetBaseException().Message.Trim();
        return message.Length == 0 ? UiText.RetryUpdate : message;
    }
}
