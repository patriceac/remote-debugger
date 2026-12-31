using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record ConnectedReply(string Id, bool Ok, string? TargetId, string? Machine,
    JsonElement Data, string? Error = null, string? Message = null, bool? RpcOk = null, int? ExitCode = null);

internal sealed record LocalCommand(string Id, string Operation, string TargetId, string View, string Role, string SessionId, int TimeoutSeconds, string DeviceId = "",
    string FrameId = "", int X = -1, int Y = -1, string Key = "")
{
    internal void Validate()
    {
        bool noAction = View == "" && Role == "" && SessionId == "";
        bool viewer = Role == "" && View == "" && PairingExchange.ValidHash(SessionId);
        bool frame = viewer && Guid.TryParseExact(FrameId, "N", out _);
        bool valid = Operation switch
        {
            "local.status" => TargetId == "" && noAction,
            "local.viewer_frame" => viewer,
            "local.viewer_click" => frame && X >= 0 && Y >= 0 && Key == "",
            "local.viewer_key" => frame && X == -1 && Y == -1 && ViewerFrame.VirtualKey(Key) != 0,
            "local.devices" => noAction,
            "local.connect" => noAction && DeviceId is { Length: 64 } && DeviceId.All(char.IsAsciiHexDigitUpper),
            "local.view" => View is "restore" or "tray" or "give_control" or "take_control" && Role == "" && SessionId == "",
            "local.end_support" => Role is "receiver" or "controller" && PairingExchange.ValidHash(SessionId) && View == "",
            _ => false
        };
        if (Operation is not ("local.viewer_click" or "local.viewer_key") && (FrameId != "" || X != -1 || Y != -1 || Key != "")) valid = false;
        if (!valid || (Operation != "local.connect" && DeviceId != "") || !Guid.TryParse(Id, out _) || TimeoutSeconds is < 1 or > 300)
            throw new ArgumentException("Invalid local client command.");
        if (Operation != "local.status" && (TargetId is not { Length: 38 } || !TargetId.StartsWith("local-", StringComparison.Ordinal)
            || !Guid.TryParseExact(TargetId[6..], "N", out _)))
            throw new ArgumentException("Supply the targetId from local_status.");
    }
}

public sealed partial class MainForm
{
    private readonly string localTargetId = "local-" + Guid.NewGuid().ToString("N");
    private int localOperations;
    private bool LocalDiscoveryBlocked => quitting || terminating || removingComputer;
    private bool LocalBusy => LocalDiscoveryBlocked || pairingBusy || clientUpdateBusy ||
        synchronizingAgent || FleetBusy || agent != null && IsOngoingUpdate(agent.UpdateProgress);

    internal Task<ConnectedReply> LocalCommandAsync(LocalCommand request, CancellationToken ct)
    {
        var result = new TaskCompletionSource<ConnectedReply>(TaskCreationOptions.RunContinuationsAsynchronously);
        PostUi(async () =>
        {
            localOperations++;
            try
            {
                ct.ThrowIfCancellationRequested();
                idleSince = 0;
                if (request.Operation != "local.status" && request.TargetId != localTargetId)
                    throw new RemoteOperationException("target_changed", "The desktop restarted. Check local_status again.");
                if (request.Operation != "local.status" && (request.Operation == "local.devices" ? LocalDiscoveryBlocked : LocalBusy))
                    throw new RemoteOperationException("local_busy", "The desktop is busy. Check local_status again.");
                object? data = null;
                if (request.Operation is "local.devices" or "local.connect")
                    data = await LocalDevicesAsync(request.DeviceId, ct);
                else if (request.Operation == "local.view")
                {
                    if (request.View == "tray") { if (!trayVisible) HideToTray(); }
                    else
                    {
                        if (request.View == "take_control" && !new UpdateAdminStore(root).CanControl)
                            throw new RemoteOperationException("access_denied", "Take control is unavailable on this PC.");
                        if (request.View == "give_control") SelectRole(0);
                        if (request.View == "take_control") SelectRole(1);
                        ShowWorkspace();
                    }
                }
                else if (request.Operation is "local.viewer_frame" or "local.viewer_click" or "local.viewer_key")
                    data = await ViewerCommandAsync(request, ct);
                else if (request.Operation == "local.end_support")
                {
                    var snapshot = agent?.Session;
                    bool receiver = request.Role == "receiver";
                    string? observed = receiver ? ReceiverId(snapshot) : ControllerId();
                    if (observed == null || request.SessionId != observed)
                        throw new RemoteOperationException("session_changed", "The selected session changed. Check local_status again.");
                    if (!(receiver ? await TerminateAgentSessionAsync(snapshot) : await TerminateControllerSessionAsync()))
                        throw new RemoteOperationException("end_unconfirmed", "Could not confirm termination. Check local_status again.");
                }
                result.TrySetResult(new(request.Id, true, localTargetId, Environment.MachineName, Json.Element(data ?? LocalState()), RpcOk: true));
            }
            catch (Exception ex)
            {
                result.TrySetResult(new(request.Id, false, localTargetId, Environment.MachineName, Json.Element(null),
                    ex is RemoteOperationException rpc ? rpc.Code : "local_failed", ex.Message));
            }
            finally { localOperations--; idleSince = 0; }
        });
        return result.Task;
    }

    // LAN discovery leaves the platform empty on Windows. Names and routes can change between calls.
    internal static IEnumerable<(Peer Peer, string Platform, string DeviceId)> LocalDevices(string desktop, IEnumerable<Peer> peers)
    {
        foreach (var peer in peers)
        {
            if (!peer.HasEndpoint || peer.Platform is not ("" or "windows" or "android") ||
                !PairingExchange.ValidHash(peer.Fingerprint) || !InternetSettings.IsSupportId(peer.SupportId)) continue;
            string platform = peer.IsAndroid ? "android" : "windows";
            yield return (peer, platform, Safety.Hash($"{desktop}:{platform}:{peer.Fingerprint.ToUpperInvariant()}:{peer.SupportId}"));
        }
    }

    private async Task<object?> LocalDevicesAsync(string deviceId, CancellationToken ct)
    {
        if (!PrivateInternet || !new UpdateAdminStore(root).CanControl)
            throw new RemoteOperationException("access_denied", "Connecting requires an enrolled private controller.");
        if (deviceId.Length > 0 && supportSession)
            throw new RemoteOperationException("local_busy", "A controller session is already active.");
        int generation = sessionGeneration;
        bool readOnly = LocalBusy;
        var found = await FindDevicesAsync(1500, ct);
        ct.ThrowIfCancellationRequested();
        if (LocalDiscoveryBlocked) throw new RemoteOperationException("local_busy", "The desktop is busy. Check local_status again.");
        if (found.Members != null && !readOnly && !RosterBusy && !LocalBusy && !supportSession && !fleetRefreshing)
            ApplyRoster(found.Members);
        var devices = LocalDevices(localTargetId, found.Peers);
        if (deviceId.Length == 0)
            return new { devices = devices.Select(d => new { d.DeviceId,
                name = DeviceDisplayName(d.Peer), d.Platform, lan = !InternetSettings.IsSupportId(d.Peer.Host) }).ToArray() };

        var peer = devices.SingleOrDefault(d => d.DeviceId == deviceId).Peer
            ?? throw new RemoteOperationException("device_unavailable", "That device is no longer available. Check local_devices again.");
        if (!PrivateInternet || LocalBusy || fleetRefreshing || supportSession || generation != sessionGeneration)
            throw new RemoteOperationException("local_busy", "The desktop changed during discovery. Check local_status again.");
        SelectRole(1);
        ShowWorkspace();
        SelectPeer(peer);
        await PairSelectedAsync(peer, ct);
        if (!supportSession || selectedPeer != peer || client?.Connection is not { } connection ||
            connection.IsAndroid != peer.IsAndroid || !string.Equals(connection.Fingerprint, peer.Fingerprint, StringComparison.OrdinalIgnoreCase))
            throw new RemoteOperationException("connection_failed", "The requested connection was not established. Check local_status.");
        return null;
    }

    private string? ReceiverId(SupportSessionSnapshot? session) => session is { HasPaired: true, State: "connected" or "reconnecting" }
        ? Safety.Hash($"{localTargetId}:receiver:{session.StartedUtc?.UtcTicks}:{session.State}:{session.DisconnectDeadlineUtc?.UtcTicks}") : null;

    private string? ControllerId() => supportSession && client != null
        ? Safety.Hash($"{localTargetId}:controller:{sessionGeneration}:{heartbeatHealthy}") : null;

    private object LocalState()
    {
        var incoming = agent?.Session;
        var machine = NativeMachineReceiver ? ReadMachinePresence() : null;
        // A saved session can resume in the tray before a row is selected.
        var peer = supportSession && client != null
            ? fleet.GetValueOrDefault(client.Connection.Fingerprint)?.Peer ?? selectedPeer : null;
        return new
        {
            version = typeof(MainForm).Assembly.GetName().Version?.ToString(3),
            view = trayVisible ? "tray" : rolePages.SelectedIndex == 0 ? "give_control" : "take_control",
            receiver = new
            {
                state = machine != null ? "ready" : agent?.SupportEnabled != true ? "disabled" : incoming?.State == "pairing" ? "ready" : incoming?.State,
                sessionId = ReceiverId(incoming), listening = machine != null || agent?.IsListening == true,
                relayConnected = machine?.RelayConnected ?? agent?.RelayConnected == true,
                incoming?.MobileController, incoming?.StartedUtc, incoming?.DisconnectDeadlineUtc
            },
            controller = new
            {
                state = pairingBusy ? "connecting" : !supportSession ? "idle" : heartbeatHealthy ? "connected" : "reconnecting",
                sessionId = ControllerId(), device = peer == null ? null : DeviceDisplayName(peer),
                route = supportSession ? liveStream != null && liveFrameFresh ? client?.ScreenRoute : client?.HeartbeatRouteName : null
            }
        };
    }
}
