using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record LocalCommand(string Id, string Operation, string TargetId, string View, string Role, string SessionId, int TimeoutSeconds, string DeviceId = "")
{
    internal void Validate()
    {
        bool noAction = View == "" && Role == "" && SessionId == "";
        bool valid = Operation switch
        {
            "local.status" => TargetId == "" && noAction,
            "local.devices" => noAction,
            "local.connect" => noAction && DeviceId is { Length: 64 } && DeviceId.All(char.IsAsciiHexDigitUpper),
            "local.view" => View is "restore" or "tray" or "give_control" or "take_control" && Role == "" && SessionId == "",
            "local.end_support" => Role is "receiver" or "controller" && PairingExchange.ValidHash(SessionId) && View == "",
            _ => false
        };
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
    private bool LocalBusy => quitting || terminating || removingComputer || pairingBusy || clientUpdateBusy ||
        synchronizingAgent || FleetBusy || agent != null && IsOngoingUpdate(agent.UpdateProgress);

    internal Task<ConnectedReply> LocalCommandAsync(LocalCommand request, CancellationToken ct)
    {
        var result = new TaskCompletionSource<ConnectedReply>(TaskCreationOptions.RunContinuationsAsynchronously);
        PostUi(async () =>
        {
            try
            {
                ct.ThrowIfCancellationRequested();
                if (request.Operation != "local.status" && request.TargetId != localTargetId)
                    throw new RemoteOperationException("target_changed", "The desktop restarted. Check local_status again.");
                if (request.Operation != "local.status" && LocalBusy)
                    throw new RemoteOperationException("local_busy", "The desktop is busy. Check local_status again.");
                object? data = null;
                if (request.Operation is "local.devices" or "local.connect")
                    data = await LocalPhonesAsync(request.DeviceId, ct);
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
        });
        return result.Task;
    }

    // A name or address can be reused. Bind the choice to this desktop, phone and sharing invitation.
    internal static string PhoneChoice(string desktop, Peer phone) =>
        Safety.Hash($"{desktop}:android:{phone.Fingerprint.ToUpperInvariant()}:{phone.SupportId}");

    private async Task<object?> LocalPhonesAsync(string deviceId, CancellationToken ct)
    {
        if (!PrivateInternet || !new UpdateAdminStore(root).CanControl)
            throw new RemoteOperationException("access_denied", "Phone control requires an enrolled private controller.");
        if (deviceId.Length > 0 && supportSession)
            throw new RemoteOperationException("local_busy", "A controller session is already active.");
        int generation = sessionGeneration;
        var found = await FindDevicesAsync(1500, ct);
        ct.ThrowIfCancellationRequested();
        if (removingComputer || quitting) throw new RemoteOperationException("local_busy", "The desktop is busy. Check local_status again.");
        if (found.Members != null && !RosterBusy && !LocalBusy && !supportSession && !fleetRefreshing)
            ApplyRoster(found.Members);
        var phones = found.Peers.Where(p => p.IsAndroid && PairingExchange.ValidHash(p.Fingerprint) &&
            InternetSettings.IsSupportId(p.SupportId));
        if (deviceId.Length == 0)
            return new { devices = phones.Select(p => new { deviceId = PhoneChoice(localTargetId, p),
                name = DeviceDisplayName(p), p.Platform, lan = !InternetSettings.IsSupportId(p.Host) }).ToArray() };

        var phone = phones.SingleOrDefault(p => PhoneChoice(localTargetId, p) == deviceId)
            ?? throw new RemoteOperationException("device_unavailable", "That phone is no longer waiting. Check local_devices again.");
        if (!PrivateInternet || LocalBusy || fleetRefreshing || supportSession || generation != sessionGeneration)
            throw new RemoteOperationException("local_busy", "The desktop changed during discovery. Check local_status again.");
        SelectRole(1);
        ShowWorkspace();
        SelectPeer(phone);
        await PairSelectedAsync(phone, ct);
        if (!supportSession || client?.Connection.IsAndroid != true || selectedPeer != phone)
            throw new RemoteOperationException("connection_failed", "The phone connection was not established. Check local_status and the phone.");
        return null;
    }

    private string? ReceiverId(SupportSessionSnapshot? session) => session is { HasPaired: true, State: "connected" or "reconnecting" }
        ? Safety.Hash($"{localTargetId}:receiver:{session.StartedUtc?.UtcTicks}:{session.State}:{session.DisconnectDeadlineUtc?.UtcTicks}") : null;

    private string? ControllerId() => supportSession && client != null
        ? Safety.Hash($"{localTargetId}:controller:{sessionGeneration}:{heartbeatHealthy}") : null;

    private object LocalState()
    {
        var incoming = agent?.Session;
        return new
        {
            version = typeof(MainForm).Assembly.GetName().Version?.ToString(3),
            view = trayVisible ? "tray" : rolePages.SelectedIndex == 0 ? "give_control" : "take_control",
            receiver = new
            {
                state = agent?.SupportEnabled != true ? "disabled" : incoming?.State == "pairing" ? "ready" : incoming?.State,
                sessionId = ReceiverId(incoming), listening = agent?.IsListening == true, relayConnected = agent?.Internet?.Connected == true,
                incoming?.MobileController, incoming?.StartedUtc, incoming?.DisconnectDeadlineUtc
            },
            controller = new
            {
                state = pairingBusy ? "connecting" : !supportSession ? "idle" : heartbeatHealthy ? "connected" : "reconnecting",
                sessionId = ControllerId(), device = supportSession ? selectedPeer?.Name : null,
                route = supportSession ? liveStream != null && liveFrameFresh ? client?.ScreenRoute : client?.HeartbeatRouteName : null
            }
        };
    }
}
