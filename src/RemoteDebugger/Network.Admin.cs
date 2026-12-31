using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using Wire = RemoteDebugger.NativeRpc;
#endif

namespace RemoteDebugger;

public sealed partial class AgentServer
{
#if !RD_NATIVE_DESKTOP
    internal static bool IsUpdateSessionOperation(string operation) => operation is
        "update.open" or "update.snapshot" or "update.challenge" or "update.begin" or "update.status" or
        "update.chunk" or "update.chunk.binary" or "update.transfer" or "update.stage" or "update.commit" or "update.resume" or "update.health" or
        "update.confirm" or "update.cancel" or "update.release" or "platform.ensureCurrent" or "session.heartbeat" or "session.disconnect";
#endif

    private async Task ServeAdminAsync(Stream stream, Request request, CancellationToken ct)
    {
        try
        {
            if (!SupportEnabled || Volatile.Read(ref terminating) != 0 || !PairingExchange.ValidHash(request.BinarySha256))
                throw new UnauthorizedAccessException("This device is not available for updates.");
            // Fresh challenge on this TLS connection: proofs cannot be replayed on
            // another socket, device, operation or executable.
            string nonce = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
            await Wire.WriteAsync(stream, Reply.Success(request.Id, new { nonce }), ct);
            var proof = await Wire.ReadAsync<JsonElement>(stream, ct);
            UpdateAdminProof.Verify(proof.Str("authorization"), nonce, Fingerprint, request.Operation, request.BinarySha256!);
            var controller = privateProfile == null ? null : await AcceptControllerAsync(proof.Str("ticket"), null, ct);
            if (!SupportEnabled)
                throw new UnauthorizedAccessException("Receiving support is disabled on this device.");
            if (request.Operation == "admin.wake")
            {
                var sent = await WakeOnLan.SendAsync(request.Args.Str("macAddress"), "", request.Args.Int("port", 9), ct);
                await Wire.WriteAsync(stream, Reply.Success(request.Id, sent), ct);
                return;
            }
            if (request.Operation == "admin.inspect")
            {
                await Wire.WriteAsync(stream, Reply.Success(request.Id, new
                {
                    snapshot = await updates.SnapshotAsync(ct, request.Args.TryGetProperty("versionOnly", out var versionOnly) && versionOnly.ValueKind == JsonValueKind.True),
                    canCheckNow = UpdaterEnrollment.Ready && SupportInstaller.HasMachineUpdater, busy = Session.HasPaired && !updateOnly,
                    allWindowsUsers = WindowsSharing.Enabled(WindowsSharingScope),
                    administratorSignedIn = WindowsAdmin.ReceiverIsAdministrator(),
                    consoleChange = UnattendedSupport.ConsoleChange,
                    console = ConsolePosition(),
                    serviceOwned = serviceDesktop != null,
                    desktopGeneration = serviceDesktop?.State.Generation,
                    desktopAttached = serviceDesktop?.Available,
                    desktopReady = serviceDesktop?.Ready, desktopFailure = serviceDesktop?.Failure, desktopSetup = serviceDesktop?.Setup,
                    receiverMode = serviceDesktop?.State.Mode switch {
                        ReceiverMode.Registered => "desktop", ReceiverMode.SignedOut => "signedOut", ReceiverMode.LockScreen => "lockScreen",
                        ReceiverMode.Disabled => "switching", _ => UnattendedSupport.IsLockScreenOnly ? "lockScreen" :
                            UnattendedSupport.IsPresence ? "presence" : UnattendedSupport.IsWorker ? "signedOut" : "desktop" },
                    updating = Session.HasPaired && updateOnly || updates.PendingExitPlan != null,
                    reclaimable = (resumed == null || updates.ControllerSynchronized) &&
                        CanReclaimUpdateSession(updateOnly, Session, updates.PendingExitPlan, HasActiveUpdateOperation),
                    fingerprint = Fingerprint, computer = Environment.MachineName
                }), ct);
                return;
            }
            await pairingSlot.WaitAsync(ct);
            try
            {
                ReclaimDisconnectedUpdateSession();
                if (request.Operation == "admin.checkNow")
                {
                    // A support grant would mark the PC busy and defer the very update being requested.
                    if (!SupportEnabled || Session.HasPaired || updates.PendingExitPlan != null)
                        throw new InvalidOperationException(UiText.DeviceInUse);
                    var result = controller != null && !UnattendedSupport.IsWorker && !File.Exists(SupportPlatformPaths.ConfigurationPath) &&
                        request.Args.TryGetProperty("checkProof", out var check) && check.ValueKind == JsonValueKind.True
                        ? await MachineUpdateCheck.RequestAsync(stream, request, ct)
                        : await SupportPlatform.BrokerCallAsync("updater.checkNow", new { }, ct, 10);
                    await Wire.WriteAsync(stream, Reply.Success(request.Id, result), ct);
                    return;
                }
                lock (authLock)
                {
                    if (!SupportEnabled || Session.HasPaired || updates.PendingExitPlan != null)
                        throw new InvalidOperationException("This device is in use. Retry its update after the current session ends.");
                    string token = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
                    tokenHash = Safety.Hash(token); controllerBinaryHash = request.BinarySha256!; controllerMobileKey = null;
                    BindController(controller);
                    updateOnly = true; grantLifetime.Cancel(); grantLifetime = new();
                    updates.ResetControllerSynchronization();
                    session.Pair(Safety.Equal(controllerBinaryHash, ExecutableIdentity.Sha256));
                    proof = Json.Element(new { token });
                }
                await Wire.WriteAsync(stream, Reply.Success(request.Id, proof), ct);
            }
            finally { pairingSlot.Release(); }
        }
        catch (Exception ex) when (ex is UnauthorizedAccessException or InvalidOperationException or ArgumentException or IOException or TimeoutException)
        { await Wire.WriteAsync(stream, Reply.Failure(request.Id, "admin_rejected", ex.Message), ct); }
    }

    private void ReleaseUpdateSession()
    {
        lock (authLock)
            ReleaseUpdateSessionUnsafe();
    }

    private void ReclaimDisconnectedUpdateSession()
    {
        lock (authLock)
        {
            if (CanReclaimUpdateSession(updateOnly, Session, updates.PendingExitPlan, HasActiveUpdateOperation))
                ReleaseUpdateSessionUnsafe();
        }
    }

    private bool HasActiveUpdateOperation => updateGate.CurrentCount == 0 || !running.IsEmpty;

    internal static bool CanReclaimUpdateSession(bool updateOnly, SupportSessionSnapshot session, UpdateExitPlan? pendingExitPlan,
        bool hasActiveOperation = false) =>
        updateOnly && session.HasPaired && !session.Connected && pendingExitPlan == null && !hasActiveOperation;

    private void ReleaseUpdateSessionUnsafe()
    {
        tokenHash = ""; controllerBinaryHash = ""; controllerMobileKey = null; BindController(null); updateOnly = false;
        grantLifetime.Cancel(); grantLifetime = new(); resumeStore.Clear(); resumed = null;
        Operations.Maintenance.End(); updates.ResetControllerSynchronization();
        session.ResetForPairing();
        if (SupportEnabled)
        {
            if (privateProfile != null) Pairing.OpenPrivate(); else Pairing.Open();
        }
    }
}

public sealed partial class RemoteClient
{
    internal async Task<JsonElement> AdminRequestAsync(string operation, CancellationToken ct, object? args = null)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(30));
        await using var stream = await OpenTransportAsync(deadline.Token);
        string id = Guid.NewGuid().ToString();
        var parameters = Json.Element(args ?? new { });
        // Only the authenticated feed report can select the updater we sign for.
        string updater = operation == "admin.checkNow" ? parameters.Str("updater") : "";
        if (operation == "admin.checkNow") parameters = Json.Element(new { checkProof = AgentServer.ValidPrivateIdentity(updater) });
        await Wire.WriteAsync(stream, new Request(id, "", operation, parameters, 30, controllerBinarySha256), deadline.Token);
        var challenge = Require(await Wire.ReadAsync<Reply>(stream, deadline.Token));
        string authorization = new UpdateAdminStore(AdminRoot).Sign(challenge.Str("nonce"), Connection.Fingerprint, operation, controllerBinarySha256);
        string? ticket = await PrivateAccess.GrantAsync(AdminRoot, Connection.Fingerprint, deadline.Token);
        await Wire.WriteAsync(stream, new { authorization, ticket }, deadline.Token);
        var result = Require(await Wire.ReadAsync<Reply>(stream, deadline.Token));
        if (operation == "admin.checkNow" && AgentServer.ValidPrivateIdentity(updater) && result.Str("checkNonce") is { Length: > 0 } nonce)
        {
            string proof = new UpdateAdminStore(AdminRoot).Sign(nonce, updater, "updater.checkNow", controllerBinarySha256);
            await Wire.WriteAsync(stream, proof, deadline.Token);
            result = Require(await Wire.ReadAsync<Reply>(stream, deadline.Token));
        }
        if (operation == "admin.connect") Connection = Connection with { Token = result.Str("token") };
        return result;
    }

    internal async Task ReleaseUpdateAsync(CancellationToken ct)
    {
        try { Require(await CallAsync("update.release", ct: ct, seconds: 35)); }
        finally { await CloseUpdateChannelAsync(); await ClearCommandChannelsAsync(); }
    }
}
