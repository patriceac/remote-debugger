using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private RestartResumeStore restartStore = null!;
    private RestartAuthorization? restartAuthorization;
    private string? completedRestartTicketHash;
    private readonly SemaphoreSlim powerGate = new(1, 1);
    private string? powerOperationId;
    public bool PowerRestartArmed { get; private set; }
    public bool PowerShutdownArmed { get; private set; }

    private async Task<Reply> HandlePowerAsync(Request request, CancellationToken ct)
    {
        await powerGate.WaitAsync(ct);
        try
        {
            if (request.Operation == "power.resume")
            {
#if RD_NATIVE_DESKTOP
                var decision = NativePower.Returning(new
                {
                    step = "resume", presented = Safety.Hash(request.Args.Str("ticket")),
                    completed = completedRestartTicketHash, expected = restartAuthorization?.TicketHash,
                    remaining = (restartAuthorization?.ExpiresUtc - DateTimeOffset.UtcNow)?.Ticks ?? 0
                });
                if (decision == NativePower.Reply.Complete)
                    return Reply.Success(request.Id, new { resumed = true, binaryMatched = Session.BinaryMatched, ready = true });
                if (decision != NativePower.Reply.Resume || restartAuthorization == null)
#else
                if (completedRestartTicketHash != null && Safety.Equal(completedRestartTicketHash, Safety.Hash(request.Args.Str("ticket"))))
                    return Reply.Success(request.Id, new { resumed = true, binaryMatched = Session.BinaryMatched, ready = true });
                if (restartAuthorization == null || restartAuthorization.ExpiresUtc <= DateTimeOffset.UtcNow ||
                    !Safety.Equal(restartAuthorization.TicketHash, Safety.Hash(request.Args.Str("ticket"))))
#endif
                    return Reply.Failure(request.Id, "resume_denied", "Restart reconnect authorization is invalid or expired.");
                // The ticket remains usable until the controller acknowledges a fresh, controllable desktop.
                resumeAccepted = true; session.Observe();
                if (UnattendedSupport.IsWorker) await UnattendedSupport.PublishHandoffAsync(this, ct);
                return Reply.Success(request.Id, new { resumed = true, binaryMatched = Session.BinaryMatched, signedOut = UnattendedSupport.IsWorker,
                    restoreUnlocked = UnattendedSupport.IsWorker && restartAuthorization.RestoreUnlocked });
            }
            if (request.Operation == "power.ready")
            {
#if RD_NATIVE_DESKTOP
                bool worker = UnattendedSupport.IsWorker;
                var decision = NativePower.Returning(new
                {
                    step = "ready", completed = completedRestartTicketHash != null, granted = restartAuthorization != null,
                    accepted = resumeAccepted, worker,
                    desktop = !worker && restartAuthorization != null && resumeAccepted && DesktopCapture.UserDesktopIsActive
                });
                if (decision == NativePower.Reply.Complete) return Reply.Success(request.Id, new { ready = true });
                if (restartAuthorization == null || decision is not (NativePower.Reply.Pending or NativePower.Reply.Acknowledge))
                    throw new InvalidOperationException("No resumed restart session.");
                if (decision == NativePower.Reply.Pending)
#else
                if (completedRestartTicketHash != null) return Reply.Success(request.Id, new { ready = true });
                if (restartAuthorization == null || !resumeAccepted) throw new InvalidOperationException("No resumed restart session.");
                if (UnattendedSupport.IsWorker || !DesktopCapture.UserDesktopIsActive)
#endif
                    return Reply.Failure(request.Id, "sign_in_pending", "Waiting for the unlocked Windows desktop.");
                _ = await SupportPlatform.BrokerCallAsync("power.returned", new { }, ct);
                completedRestartTicketHash = restartAuthorization.TicketHash;
                restartStore.Clear(); restartAuthorization = null; session.CompleteRestart();
                PowerRestartArmed = false; powerOperationId = null;
                return Reply.Success(request.Id, new { ready = true });
            }
            if (request.Operation == "power.cancelWait")
            {
                if (request.Args.TryGetProperty("operationId", out var operationId))
                {
                    if (UnattendedSupport.IsWorker)
                        _ = await SupportPlatform.BrokerCallAsync("power.abandonRestart", new { operationId = operationId.GetString(), signInGrantHash = Safety.Hash(request.Token ?? "") }, ct);
                    else if (operationId.GetString() != (powerOperationId ?? restartAuthorization?.OperationId))
                        return Reply.Failure(request.Id, "restart_changed", "The restart operation changed.");
                }
                if (powerOperationId != null)
                    RecordPowerCancellation(await SupportPlatform.BrokerCallAsync("power.cancel", new { operationId = powerOperationId }, ct));
                restartStore.Clear(); restartAuthorization = null; PowerRestartArmed = false; PowerShutdownArmed = false; powerOperationId = null;
                session.End(); Operations.Clipboard?.Pause();
                return Reply.Success(request.Id, new { waitingStopped = true });
            }
            if (!Operations.Maintenance.Enabled || !Operations.Maintenance.CurrentStatus.Active)
                throw new InvalidOperationException("The support helper must be active to manage this device's power.");
            if (request.Operation == "power.cancel")
            {
                var cancelled = await SupportPlatform.BrokerCallAsync("power.cancel", request.Args, ct);
                if (cancelled.TryGetProperty("cancelled", out var value) && value.ValueKind == JsonValueKind.True)
                {
                    restartStore.Clear(); PowerRestartArmed = false; PowerShutdownArmed = false; powerOperationId = null; session.CompleteRestart();
                    RecordPowerCancellation(cancelled);
                }
                return Reply.Success(request.Id, cancelled);
            }
            if (request.Operation is "power.preflight" or "power.validateLogin")
                return Reply.Success(request.Id, await SupportPlatform.BrokerCallAsync(request.Operation, request.Args, ct));
            if (request.Operation != "power.issue") throw new ArgumentException("Unsupported power operation.");
            if (PowerRestartArmed || PowerShutdownArmed) throw new InvalidOperationException("A power request is already active.");
            string action = request.Args.Str("action"), id = request.Args.Str("operationId");
            (string Ticket, RestartAuthorization Authorization)? reconnect = null;
            try
            {
                if (action == "restart")
                {
                    lock (authLock) reconnect = restartStore.Create(tokenHash, controllerBinaryHash, ExecutableIdentity.Sha256, id, controllerFingerprint);
                    restartStore.RegisterStartup(); session.AwaitRestart(reconnect.Value.Authorization.ExpiresUtc);
                }
                var issued = await SupportPlatform.BrokerCallAsync("power.issue", new
                {
                    operationId = id, action, oneTimeLogin = request.Args.TryGetProperty("oneTimeLogin", out var once) && once.ValueKind == JsonValueKind.True,
                    password = request.Args.Str("password"), restart = reconnect?.Authorization
                }, ct);
                powerOperationId = id;
                PowerRestartArmed = action == "restart"; PowerShutdownArmed = action == "shutdown";
                Operations.Clipboard?.Pause();
                Operations.Diagnostics.PlannedExit(new(Environment.MachineName, "agent", typeof(AgentServer).Assembly.GetName().Version?.ToString() ?? ""));
                return Reply.Success(request.Id, new { issued, reconnectTicket = reconnect?.Ticket, reconnectExpiresUtc = reconnect?.Authorization.ExpiresUtc });
            }
            catch
            {
                restartStore.Clear(); session.CompleteRestart(); throw;
            }
        }
        catch (Exception ex) when (ex is InvalidOperationException or UnauthorizedAccessException or IOException or ArgumentException)
        { return Reply.Failure(request.Id, "power_failed", ex.Message); }
        finally { powerGate.Release(); }
    }

    private async Task CancelPlannedPowerAsync(CancellationToken ct)
    {
        if (powerOperationId != null)
        {
            RecordPowerCancellation(await SupportPlatform.BrokerCallAsync("power.cancel", new { operationId = powerOperationId }, ct));
            powerOperationId = null;
        }
        restartStore.Clear(); restartAuthorization = null; PowerRestartArmed = false; PowerShutdownArmed = false;
    }

    private void RecordPowerCancellation(JsonElement result)
    {
        if (result.TryGetProperty("cancelled", out var cancelled) && cancelled.ValueKind == JsonValueKind.True)
            Operations.Diagnostics.CancelPlannedExit(new(Environment.MachineName, "agent", typeof(AgentServer).Assembly.GetName().Version?.ToString() ?? ""));
    }
}
