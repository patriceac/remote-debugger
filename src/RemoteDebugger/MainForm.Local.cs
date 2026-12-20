using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record LocalCommand(string Id, string Operation, string TargetId, string View, string Role, string SessionId, int TimeoutSeconds)
{
    internal void Validate()
    {
        bool valid = Operation switch
        {
            "local.status" => TargetId == "" && View == "" && Role == "" && SessionId == "",
            "local.view" => View is "restore" or "tray" or "give_control" or "take_control" && Role == "" && SessionId == "",
            "local.end_support" => Role is "receiver" or "controller" && PairingExchange.ValidHash(SessionId) && View == "",
            _ => false
        };
        if (!valid || !Guid.TryParse(Id, out _) || TimeoutSeconds is < 1 or > 300)
            throw new ArgumentException("Invalid local client command.");
        if (Operation != "local.status" && (TargetId is not { Length: 38 } || !TargetId.StartsWith("local-", StringComparison.Ordinal)
            || !Guid.TryParseExact(TargetId[6..], "N", out _)))
            throw new ArgumentException("Supply the targetId from local_status.");
    }
}

public sealed partial class MainForm
{
    private readonly string localTargetId = "local-" + Guid.NewGuid().ToString("N");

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
                if (request.Operation != "local.status" && (quitting || terminating || pairingBusy || clientUpdateBusy ||
                    synchronizingAgent || FleetBusy || agent != null && IsOngoingUpdate(agent.UpdateProgress)))
                    throw new RemoteOperationException("local_busy", "The desktop is busy. Check local_status again.");
                if (request.Operation == "local.view")
                {
                    if (request.View == "tray") { if (!trayVisible) HideToTray(); }
                    else
                    {
                        if (request.View == "take_control" && !new UpdateAdminStore(root).IsAdmin)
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
                result.TrySetResult(new(request.Id, true, localTargetId, Environment.MachineName, Json.Element(LocalState()), RpcOk: true));
            }
            catch (Exception ex)
            {
                result.TrySetResult(new(request.Id, false, localTargetId, Environment.MachineName, Json.Element(null),
                    ex is RemoteOperationException rpc ? rpc.Code : "local_failed", ex.Message));
            }
        });
        return result.Task;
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
