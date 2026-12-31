using System.Diagnostics;
using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using BulkTransfer = RemoteDebugger.NativeTransfer;
using Wire = RemoteDebugger.NativeRpc;
#endif

namespace RemoteDebugger;

public delegate Task<UpdateReconnectGrant> UpdateReconnectGrantFactory(UpdateCommitContext context, CancellationToken ct);

internal sealed record AgentUpdateTransfer(
    ExecutableSnapshot Candidate,
    DateTimeOffset CreatedUtc,
    bool BrokerStaged = false,
    UpdateReconnectGrant? Reconnect = null);

internal enum UpdateRemoteHealthReadiness
{
    PendingStartupHealth,
    Ready
}

public sealed class AgentUpdateService : IDisposable
{
    internal const int StageBrokerTimeoutSeconds = SupportOperationTimeouts.UpdateStageSeconds;
    private static readonly HashSet<string> Operations = new(StringComparer.Ordinal)
    {
        "update.snapshot", "update.challenge", "update.begin", "update.status", "update.chunk", "update.chunk.binary", "update.stage",
        "update.commit", "update.health", "update.cancel", "update.confirm"
    };

    private readonly string transferRoot;
    private readonly UpdateReconnectGrantFactory reconnectGrantFactory;
    private readonly SemaphoreSlim transferGate = new(1, 1);
    private int controllerSynchronized;
    private int disposed;
    private string? activeTransactionId;
    private string? verifiedTransactionId;
    private UpdateExitPlan? pendingExitPlan;
    private AgentUpdateProgress progress = new("idle", 0, 0);
    private readonly Func<string> targetFingerprint;
    private readonly Func<CancellationToken, Task<ExecutableSnapshot>> currentVersion;
    private readonly Func<string, object, CancellationToken, Task<JsonElement>> callBroker;
    private string updateChallenge = "";
    private DateTimeOffset challengeExpires;

    public event Action? UpdateRestartRequested;

    public AgentUpdateService(string root, UpdateReconnectGrantFactory reconnectGrantFactory, Func<string>? targetFingerprint = null)
        : this(root, reconnectGrantFactory, targetFingerprint, SupportPlatform.GetCurrentVersionAsync,
            (operation, args, ct) => SupportPlatform.BrokerCallAsync(operation, args, ct)) { }

    internal AgentUpdateService(string root, UpdateReconnectGrantFactory reconnectGrantFactory, Func<string>? targetFingerprint,
        Func<CancellationToken, Task<ExecutableSnapshot>> currentVersion,
        Func<string, object, CancellationToken, Task<JsonElement>> callBroker, string[]? launch = null)
    {
        this.currentVersion = currentVersion;
        this.callBroker = callBroker;
        this.targetFingerprint = targetFingerprint ?? (() => "");
        transferRoot = Path.Combine(Path.GetFullPath(root), "updates");
        this.reconnectGrantFactory = reconnectGrantFactory ?? throw new ArgumentNullException(nameof(reconnectGrantFactory));
        Directory.CreateDirectory(transferRoot);
        launch ??= Environment.GetCommandLineArgs();
        int transactionIndex = Array.IndexOf(launch, "--update-transaction");
        if (transactionIndex >= 0 && transactionIndex + 1 < launch.Length && Guid.TryParseExact(launch[transactionIndex + 1], "N", out _))
        {
            activeTransactionId = launch[transactionIndex + 1];
            try
            {
                string meta = MetaPath(activeTransactionId);
                if (File.Exists(meta))
                {
                    var transfer = JsonSerializer.Deserialize<AgentUpdateTransfer>(File.ReadAllText(meta), Json.Options);
                    if (transfer != null) SetProgress("restarting", transfer.Candidate.Size, transfer.Candidate.Size);
                }
            }
            catch (Exception ex) when (ex is IOException or JsonException) { }
        }
    }

    public bool ControllerSynchronized => Volatile.Read(ref controllerSynchronized) != 0;
    public UpdateExitPlan? PendingExitPlan => Volatile.Read(ref pendingExitPlan);
    public AgentUpdateProgress Progress => Volatile.Read(ref progress);
    public bool IsOperation(string operation) => Operations.Contains(operation);
    public void ResetControllerSynchronization()
    {
        Volatile.Write(ref controllerSynchronized, 0);
        SetProgress("idle", 0, 0);
    }

    public async Task<Reply> DispatchAsync(Request request, CancellationToken ct, ReadOnlyMemory<byte> binaryChunk = default)
    {
        try
        {
            if (!IsOperation(request.Operation)) return Reply.Failure(request.Id, "unknown_update_operation", "Unknown update operation.");
            object result = request.Operation switch
            {
                "update.snapshot" => await SnapshotAsync(ct, request.Args.TryGetProperty("versionOnly", out var versionOnly) && versionOnly.ValueKind == JsonValueKind.True),
                "update.challenge" => await WithTransferGateAsync(() => Task.FromResult(NewChallenge()), ct),
                "update.begin" => await WithTransferGateAsync(() => BeginAsync(request.Args, ct), ct),
                "update.status" => await WithTransferGateAsync(() => TransferStatusAsync(request.Args, ct), ct),
                "update.chunk" => await WithTransferGateAsync(() => ChunkAsync(request.Args, Convert.FromBase64String(request.Args.Str("data")), ct), ct),
                "update.chunk.binary" => await WithTransferGateAsync(() => ChunkAsync(request.Args, binaryChunk, ct), ct),
                "update.stage" => await WithTransferGateAsync(() => StageAsync(request.Args, ct), ct),
                "update.commit" => await CommitAsync(request.Args, ct),
                "update.health" => await HealthAsync(request.Args, ct),
                "update.cancel" => await WithTransferGateAsync(() => CancelAsync(request.Args, ct), ct),
                "update.confirm" => await ConfirmAsync(request.Args, ct),
                _ => throw new ArgumentException("Unknown update operation.")
            };
            return Reply.Success(request.Id, result);
        }
        catch (OperationCanceledException) { return Reply.Failure(request.Id, "update_cancelled", "Update operation was cancelled."); }
        catch (UnauthorizedAccessException ex) { return Reply.Failure(request.Id, "update_trust_rejected", ex.Message); }
        catch (Exception ex) when (ex is ArgumentException or InvalidDataException or InvalidOperationException or IOException or JsonException)
        {
            return Reply.Failure(request.Id, "update_failed", ex.Message);
        }
    }

    /// <summary>Call after the successful update.commit reply has reached the controller.</summary>
    public void NotifyReplySent(Request request, Reply reply)
    {
        if (request.Operation != "update.commit" || !reply.Ok) return;
        string transactionId = reply.Data.Str("transactionId");
        var deadline = reply.Data.GetProperty("plannedDisconnectDeadlineUtc").GetDateTimeOffset();
        Volatile.Write(ref pendingExitPlan, new UpdateExitPlan(transactionId, deadline));
        UpdateRestartRequested?.Invoke();
    }

    internal async Task<object> SnapshotAsync(CancellationToken ct, bool versionOnly = false)
    {
        var agent = await currentVersion(ct);
        string? serviceVersion = File.Exists(SupportPlatformPaths.ServiceExecutable)
            ? FileVersionInfo.GetVersionInfo(SupportPlatformPaths.ServiceExecutable).FileVersion : null;
        if (versionOnly)
            return new { agent, serviceVersion, independentUpdater = UpdaterEnrollment.Ready, wakeAdapters = WakeOnLan.GetAdapters() };
        // This authenticated update RPC also checks readiness on older brokers,
        // without invoking their general status / PowerShell firewall inventory.
        JsonElement? transaction = null;
        string message = "Privileged update service is ready.";
        try { transaction = await callBroker("update.status", new { }, ct); }
        catch (Exception ex) when (ex is IOException or InvalidOperationException or UnauthorizedAccessException or
                                       System.ComponentModel.Win32Exception or TimeoutException)
        { message = ex.Message; }
        bool available = transaction.HasValue;
        if (Volatile.Read(ref activeTransactionId) is { } pending && transaction is { } decision &&
            decision.Str("transactionId") == pending && decision.Str("state") == nameof(UpdateTransactionState.Completed) &&
            !File.Exists(UpdateTrial.Marker) && decision.TryGetProperty("candidate", out var candidate) &&
            UpdatePolicy.FixedHexEquals(candidate.Str("sha256"), agent.Sha256))
            await FinishTrialAsync(pending, agent.Size, ct);
        bool provisioned = available || File.Exists(SupportPlatformPaths.ConfigurationPath);
        var platform = new SupportPlatformStatus(available ? SupportPlatformAvailability.Ready : SupportPlatformAvailability.Unavailable,
            provisioned, available, available, false, !provisioned, message,
            available ? agent.Path : null, available ? agent.SignerThumbprint : null, null);
        return new { agent, serviceVersion, platform, transaction, independentUpdater = UpdaterEnrollment.Ready, signedOut = UnattendedSupport.IsWorker && !UnattendedSupport.ScreenOnly, requiresUpdateAdmin = true, controllerSynchronized = ControllerSynchronized, actualRunningSha256 = agent.Sha256, wakeAdapters = WakeOnLan.GetAdapters() };
    }

    private object NewChallenge()
    {
        updateChallenge = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
        challengeExpires = DateTimeOffset.UtcNow.AddMinutes(1);
        return new { nonce = updateChallenge };
    }

    private async Task<object> BeginAsync(JsonElement args, CancellationToken ct)
    {
        if (UpdaterEnrollment.Ready)
            throw new InvalidOperationException("Updates are now delivered by the independent Windows updater.");
        if (UnattendedSupport.IsWorker || UpdateTrial.IsPending)
            throw new InvalidOperationException("Updates require a signed-in desktop with no trial in progress.");
        string transactionId = ValidateTransactionId(args.Str("transactionId"));
        var candidate = args.GetProperty("candidate").Deserialize<ExecutableSnapshot>(Json.Options) ?? throw new InvalidDataException("Missing controller executable snapshot.");
        candidate.Validate();
        if (updateChallenge.Length == 0 || challengeExpires <= DateTimeOffset.UtcNow)
            throw new UnauthorizedAccessException("Request a fresh administrator challenge before updating.");
        string nonce = updateChallenge; updateChallenge = "";
        UpdateAdminProof.Verify(args.Str("authorization"), nonce, targetFingerprint(), "update.begin", candidate.Sha256);
        UpdatePolicy.RequireNewerRelease(candidate, await currentVersion(ct));
        string meta = MetaPath(transactionId), partial = PartialPath(transactionId);
        if (File.Exists(meta))
        {
            var existing = await LoadTransferAsync(transactionId, ct);
            if (existing.Candidate.Size != candidate.Size || !UpdatePolicy.FixedHexEquals(existing.Candidate.Sha256, candidate.Sha256) ||
                !UpdatePolicy.FixedHexEquals(existing.Candidate.SignerThumbprint, candidate.SignerThumbprint))
                throw new IOException("Transaction id already identifies different executable bytes.");
            Volatile.Write(ref activeTransactionId, transactionId);
            long offset = new FileInfo(partial).Length;
            SetProgress("transferring", offset, candidate.Size);
            return new { transactionId, offset, candidate.Size, bulkTransfer = true };
        }
        string temp = meta + ".new";
        await File.WriteAllTextAsync(temp, JsonSerializer.Serialize(new AgentUpdateTransfer(candidate, DateTimeOffset.UtcNow), Json.Options), ct);
        File.Move(temp, meta, false);
        using (File.Create(partial)) { }
        Volatile.Write(ref activeTransactionId, transactionId);
        SetProgress("transferring", 0, candidate.Size);
        return new { transactionId, offset = 0L, candidate.Size, bulkTransfer = true };
    }

    private async Task<object> TransferStatusAsync(JsonElement args, CancellationToken ct)
    {
        string transactionId = ValidateTransactionId(args.Str("transactionId"));
        var transfer = await LoadTransferAsync(transactionId, ct);
        long offset = new FileInfo(PartialPath(transactionId)).Length;
        SetProgress("transferring", offset, transfer.Candidate.Size);
        return new { transactionId, offset, transfer.Candidate.Size };
    }

    internal async Task ReceiveAsync(Stream channel, Request request, Action activity, CancellationToken ct)
    {
        await transferGate.WaitAsync(ct);
        try
        {
            string transactionId = ValidateTransactionId(request.Args.Str("transactionId"));
            var transfer = await LoadTransferAsync(transactionId, ct);
            await using (var file = new FileStream(PartialPath(transactionId), FileMode.Open, FileAccess.ReadWrite,
                FileShare.None,
#if RD_NATIVE_DESKTOP
                BulkTransfer.FileBufferSize,
#else
                BulkTransfer.ChunkSize,
#endif
                FileOptions.Asynchronous | FileOptions.SequentialScan))
            {
                if (file.Length > transfer.Candidate.Size) throw new InvalidDataException("Update exceeds its declared size.");
                file.Position = file.Length;
                await Wire.WriteAsync(channel, Reply.Success(request.Id, new { offset = file.Length, size = transfer.Candidate.Size }), ct);
                await BulkTransfer.ReceiveAsync(channel, file, file.Length, transfer.Candidate.Size,
                    bytes => { SetProgress("transferring", bytes, transfer.Candidate.Size); activity(); }, ct);
            }
            await Wire.WriteAsync(channel, Reply.Success(request.Id, new { offset = transfer.Candidate.Size }), ct);
        }
        finally { transferGate.Release(); }
    }

    private async Task<object> ChunkAsync(JsonElement args, ReadOnlyMemory<byte> data, CancellationToken ct)
    {
        string transactionId = ValidateTransactionId(args.Str("transactionId"));
        var transfer = await LoadTransferAsync(transactionId, ct);
        if (data.Length is < 1 or > 512 * 1024) throw new ArgumentException("Update chunk must contain at most 512 KiB.");
        long offset = args.Long("offset");
        await using var stream = File.Open(PartialPath(transactionId), FileMode.Open, FileAccess.ReadWrite, FileShare.None);
        if (offset < 0 || offset + data.Length > transfer.Candidate.Size) throw new ArgumentException("Update chunk is outside the declared executable size.");
        if (offset < stream.Length)
        {
            if (offset + data.Length > stream.Length) throw new IOException("Retry chunk overlaps the current transfer boundary.");
            stream.Position = offset;
            byte[] existing = new byte[data.Length];
            await stream.ReadExactlyAsync(existing, ct);
            if (!existing.AsSpan().SequenceEqual(data.Span)) throw new IOException("Retry chunk conflicts with received bytes.");
        }
        else
        {
            if (offset != stream.Length) throw new IOException("Unexpected update offset; query update.status and resume.");
            stream.Position = offset;
            await stream.WriteAsync(data, ct);
            await stream.FlushAsync(ct);
        }
        long acknowledged = stream.Length;
        SetProgress("transferring", acknowledged, transfer.Candidate.Size);
        return new { transactionId, offset = acknowledged };
    }

    private async Task<object> StageAsync(JsonElement args, CancellationToken ct)
    {
        string transactionId = ValidateTransactionId(args.Str("transactionId"));
        var transfer = await LoadTransferAsync(transactionId, ct);
        string partial = PartialPath(transactionId);
        SetProgress("verifying", new FileInfo(partial).Length, transfer.Candidate.Size);
        var actual = await SnapshotTransferredFileAsync(partial, ct);
        RequireTransferMatch(actual, transfer.Candidate);
        UpdatePolicy.RequireNewerRelease(actual, await SupportPlatform.CaptureCurrentExecutableAsync(ct));
        var result = await SupportPlatform.BrokerCallAsync("update.stage", new { transactionId, sourcePath = partial, candidate = transfer.Candidate }, ct, StageBrokerTimeoutSeconds);
        string metaTemp = MetaPath(transactionId) + ".new";
        await File.WriteAllTextAsync(metaTemp, JsonSerializer.Serialize(transfer with { BrokerStaged = true }, Json.Options), ct);
        File.Move(metaTemp, MetaPath(transactionId), true);
        return result;
    }

    private async Task<object> CommitAsync(JsonElement args, CancellationToken ct)
    {
        string transactionId = ValidateTransactionId(args.Str("transactionId"));
        var transfer = await LoadTransferAsync(transactionId, ct);
        if (!transfer.BrokerStaged) throw new InvalidOperationException("Update bytes must be verified and staged before commit.");
        var agent = await SupportPlatform.CaptureCurrentExecutableAsync(ct);
        DateTimeOffset plannedDeadline = DateTimeOffset.UtcNow.AddSeconds(15);
        var context = new UpdateCommitContext(transactionId, transfer.Candidate, agent, plannedDeadline);
        var reconnect = transfer.Reconnect;
        if (reconnect == null || reconnect.ExpiresUtc <= DateTimeOffset.UtcNow)
        {
            reconnect = await reconnectGrantFactory(context, ct);
            reconnect.Validate(DateTimeOffset.UtcNow);
            transfer = transfer with { Reconnect = reconnect };
            await SaveTransferAsync(transactionId, transfer, ct);
        }
        else reconnect.Validate(DateTimeOffset.UtcNow);
        string[] arguments = Environment.GetCommandLineArgs().Skip(1).ToArray();
        var armed = await SupportPlatform.BrokerCallAsync("update.arm", new
        {
            transactionId,
            reconnect,
            arguments,
            workingDirectory = Environment.CurrentDirectory
        }, ct, 60);
        SetProgress("restarting", transfer.Candidate.Size, transfer.Candidate.Size);
        return new
        {
            transactionId,
            reconnectTicket = reconnect.Ticket,
            reconnectExpiresUtc = reconnect.ExpiresUtc,
            plannedDisconnectDeadlineUtc = armed.GetProperty("plannedDisconnectDeadlineUtc").GetDateTimeOffset(),
            disconnectKind = "planned_update",
            candidate = transfer.Candidate
        };
    }

    private async Task<object> HealthAsync(JsonElement args, CancellationToken ct)
    {
        string transactionId = ValidateTransactionId(args.Str("transactionId"));
        string ticket = args.Str("ticket");
        var status = await callBroker("update.status", new { transactionId }, ct);
        if (ClassifyRemoteHealthReadiness(status) == UpdateRemoteHealthReadiness.PendingStartupHealth)
            return new { transactionId, ready = false, state = status.Str("state") };
        // A probe is evidence for the controller, never a commit decision.
        var broker = await callBroker("update.probe", new { transactionId, ticket }, ct);
        var running = await currentVersion(ct);
        Volatile.Write(ref verifiedTransactionId, transactionId);
        return new { transactionId, ready = true, ticketAccepted = true, actualRunningSha256 = running.Sha256, running, transaction = broker };
    }

    internal static UpdateRemoteHealthReadiness ClassifyRemoteHealthReadiness(JsonElement status)
    {
        string state = status.Str("state");
        return state switch
        {
            nameof(UpdateTransactionState.AwaitingStartupHealth) => UpdateRemoteHealthReadiness.PendingStartupHealth,
            nameof(UpdateTransactionState.RunningPendingRemoteHealth) or nameof(UpdateTransactionState.Completed) => UpdateRemoteHealthReadiness.Ready,
            _ => throw new InvalidOperationException($"Update cannot complete remote health from broker state '{state}': {status.Str("lastError", "no broker error was reported")}")
        };
    }

    private async Task<object> ConfirmAsync(JsonElement args, CancellationToken ct)
    {
        string expected = args.Str("sha256", args.Str("controllerBinarySha256"));
        UpdatePolicy.ValidateSha256(expected, "controller executable SHA-256");
        var running = await currentVersion(ct);
        if (!UpdatePolicy.FixedHexEquals(expected, running.Sha256))
            throw new InvalidOperationException("Agent running executable still differs from the authenticated controller executable.");
        string transactionId = args.Str("transactionId");
        if (Volatile.Read(ref activeTransactionId) != null || UpdateTrial.IsPending)
        {
            if (!Guid.TryParseExact(transactionId, "N", out _) || transactionId != Volatile.Read(ref activeTransactionId) ||
                transactionId != Volatile.Read(ref verifiedTransactionId) || string.IsNullOrEmpty(args.Str("ticket")))
                throw new InvalidOperationException("The update must pass remote health verification before confirmation.");
            JsonElement decision;
            try { decision = await callBroker("update.remoteHealthy", new { transactionId, ticket = args.Str("ticket") }, ct); }
            catch (Exception ex) when (ex is IOException or TimeoutException or InvalidOperationException)
            {
                decision = await callBroker("update.status", new { transactionId }, ct);
            }
            if (decision.Str("state") != nameof(UpdateTransactionState.Completed) || decision.Str("transactionId") != transactionId ||
                File.Exists(UpdateTrial.Marker))
                throw new InvalidOperationException("The update was not committed.");
            await FinishTrialAsync(transactionId, running.Size, ct);
        }
        Volatile.Write(ref controllerSynchronized, 1);
        SetProgress("complete", running.Size, running.Size);
        return new { confirmed = true, actualRunningSha256 = running.Sha256, running };
    }

    private async Task FinishTrialAsync(string transactionId, long size, CancellationToken ct)
    {
        var active = Volatile.Read(ref activeTransactionId);
        if (active != transactionId || !ReferenceEquals(Interlocked.CompareExchange(ref activeTransactionId, null, active), active)) return;
        Volatile.Write(ref pendingExitPlan, null);
        Volatile.Write(ref controllerSynchronized, 1);
        SetProgress("complete", size, size);
        UpdateTrial.Committed();
        try { DeleteIfExists(PartialPath(transactionId)); DeleteIfExists(MetaPath(transactionId)); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        { System.Diagnostics.Trace.WriteLine("Update staging cleanup deferred."); }
        UpdateTrial.FinalizeProfile(Path.GetDirectoryName(transferRoot)!);
        try { await UnattendedSupport.ReplayConfigurationAsync(ct); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Unattended configuration deferred: " + ex.GetType().Name); }
    }

    private async Task<object> CancelAsync(JsonElement args, CancellationToken ct)
    {
        string transactionId = ValidateTransactionId(args.Str("transactionId"));
        var transfer = await LoadTransferAsync(transactionId, ct);
        object broker = transfer.BrokerStaged
            ? await SupportPlatform.BrokerCallAsync("update.cancel", new { transactionId }, ct)
            : new { cancelled = false, reason = "Transfer had not crossed the privilege boundary." };
        DeleteIfExists(PartialPath(transactionId));
        DeleteIfExists(MetaPath(transactionId));
        if (string.Equals(Volatile.Read(ref activeTransactionId), transactionId, StringComparison.OrdinalIgnoreCase))
            Volatile.Write(ref activeTransactionId, null);
        SetProgress("idle", 0, 0);
        return new { transactionId, cancelled = true, broker };
    }

    public async Task CancelActiveAsync(CancellationToken ct)
    {
        string? transactionId = Volatile.Read(ref activeTransactionId);
        if (transactionId == null) return;
        AgentUpdateTransfer? transfer = File.Exists(MetaPath(transactionId)) ? await LoadTransferAsync(transactionId, ct) : null;
        bool brokerHasTransaction = transfer?.BrokerStaged == true;
        if (!brokerHasTransaction && transfer == null)
        {
            var status = await SupportPlatform.BrokerCallAsync("update.status", new { transactionId }, ct, 10);
            brokerHasTransaction = status.TryGetProperty("active", out var active) && active.GetBoolean();
        }
        if (!brokerHasTransaction)
        {
            DeleteIfExists(PartialPath(transactionId));
            DeleteIfExists(MetaPath(transactionId));
            Volatile.Write(ref activeTransactionId, null);
            Volatile.Write(ref pendingExitPlan, null);
            SetProgress("idle", 0, 0);
            return;
        }
        var result = await SupportPlatform.BrokerCallAsync("update.cancel", new { transactionId, relaunchPrevious = false }, ct, 25);
        string state = result.Str("state");
        if (state == nameof(UpdateTransactionState.Failed))
            throw new InvalidOperationException("Active update could not be cancelled and rolled back safely: " + result.Str("lastError"));
        if (state is not (nameof(UpdateTransactionState.Cancelled) or nameof(UpdateTransactionState.RolledBack) or nameof(UpdateTransactionState.Completed)))
            throw new InvalidOperationException("Active update did not reach a safe terminal state: " + state);
        DeleteIfExists(PartialPath(transactionId));
        DeleteIfExists(MetaPath(transactionId));
        Volatile.Write(ref activeTransactionId, null);
        Volatile.Write(ref pendingExitPlan, null);
        SetProgress("idle", 0, 0);
    }

    private async Task<ExecutableSnapshot> SnapshotTransferredFileAsync(string path, CancellationToken ct)
    {
        var signature = AuthenticodeVerifier.InspectForEnrollment(path);
        await using var stream = File.Open(path, FileMode.Open, FileAccess.Read, FileShare.Read);
        return new(Path.GetFullPath(path), stream.Length, Convert.ToHexString(await SHA256.HashDataAsync(stream, ct)),
            FileVersionInfo.GetVersionInfo(path).FileVersion, signature.SignerThumbprint);
    }

    private static void RequireTransferMatch(ExecutableSnapshot actual, ExecutableSnapshot expected)
    {
        if (actual.Size != expected.Size || !UpdatePolicy.FixedHexEquals(actual.Sha256, expected.Sha256) ||
            !UpdatePolicy.FixedHexEquals(actual.SignerThumbprint, expected.SignerThumbprint))
            throw new InvalidDataException("Completed transfer does not match the controller executable snapshot.");
    }

    private async Task<AgentUpdateTransfer> LoadTransferAsync(string transactionId, CancellationToken ct) =>
        JsonSerializer.Deserialize<AgentUpdateTransfer>(await File.ReadAllTextAsync(MetaPath(transactionId), ct), Json.Options)
        ?? throw new InvalidDataException("Update transfer metadata is empty.");

    private async Task SaveTransferAsync(string transactionId, AgentUpdateTransfer transfer, CancellationToken ct)
    {
        string temp = MetaPath(transactionId) + ".new";
        await File.WriteAllTextAsync(temp, JsonSerializer.Serialize(transfer, Json.Options), ct);
        File.Move(temp, MetaPath(transactionId), true);
    }

    private async Task<object> WithTransferGateAsync(Func<Task<object>> action, CancellationToken ct)
    {
        ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
        await transferGate.WaitAsync(ct);
        try { return await action(); }
        finally { transferGate.Release(); }
    }

    private static string ValidateTransactionId(string value) =>
        Guid.TryParseExact(value, "N", out _) ? value : throw new ArgumentException("Update transaction id must be a UUID in N format.");
    private void SetProgress(string stage, long transferredBytes, long totalBytes) =>
        Volatile.Write(ref progress, new AgentUpdateProgress(stage, transferredBytes, totalBytes));
    private string MetaPath(string transactionId) => Path.Combine(transferRoot, transactionId + ".json");
    private string PartialPath(string transactionId) => Path.Combine(transferRoot, transactionId + ".partial.exe");
    private static void DeleteIfExists(string path) { if (File.Exists(path)) File.Delete(path); }
    public void Dispose() { if (Interlocked.Exchange(ref disposed, 1) == 0) transferGate.Dispose(); }
}

internal static class AgentUpdateClient
{
    private static ExecutableSnapshot ValidatedAgent(ExecutableSnapshot controller, JsonElement snapshot)
    {
        controller.Validate();
        var agent = snapshot.GetProperty("agent").Deserialize<ExecutableSnapshot>(Json.Options) ?? throw new InvalidDataException("Agent did not return an executable snapshot.");
        agent.Validate();
        return agent;
    }

    internal static async Task<JsonElement> TransferAndCommitAsync(
        RemoteClient client,
        ExecutableSnapshot controller,
        JsonElement snapshot,
        CancellationToken ct,
        IProgress<AgentUpdateProgress>? progress = null)
    {
        NativeStandby.RequireDistributableBuild();
        try
        {
            var agent = ValidatedAgent(controller, snapshot);
            UpdatePolicy.RequireNewerRelease(controller, agent);
            RequireUpdatePlatform(snapshot);
            RequireSafeTransition(controller, agent, snapshot);
            if (!new UpdateAdminStore(client.AdminRoot).IsAdmin)
                throw new UnauthorizedAccessException("Authorize this device as an update administrator in the installer before updating clients.");

            if (!snapshot.TryGetProperty("signedOut", out _))
            {
                // Old brokers terminate their signed-out child when the service
                // restarts. Only a desktop can complete an interactive input probe.
                var until = DateTimeOffset.UtcNow.AddSeconds(SupportOperationTimeouts.PlatformStatusRoundTripSeconds);
                while (true)
                {
                    var heartbeat = RemoteClient.Require(await client.CallAsync("session.heartbeat", ct: ct, seconds: 8));
                    if (DesktopReady(heartbeat, agent)) break;
                    if (DateTimeOffset.UtcNow >= until)
                        throw new InvalidOperationException("Waiting for a signed-in Windows desktop and administrator support.");
                    await Task.Delay(1500, ct);
                }
            }

            string transactionId = controller.Sha256[..32].ToLowerInvariant();
            string authorization = "";
            if (snapshot.TryGetProperty("requiresUpdateAdmin", out var required) && required.GetBoolean())
            {
                var challenge = RemoteClient.Require(await client.CallAsync("update.challenge", ct: ct, seconds: 10));
                authorization = new UpdateAdminStore(client.AdminRoot).Sign(challenge.Str("nonce"), client.Connection.Fingerprint, "update.begin", controller.Sha256);
            }
            var begin = RemoteClient.Require(await client.SendUpdateAsync("update.begin", new { transactionId, candidate = controller, authorization }, ct, seconds: 30));
            long offset = begin.Long("offset");
            if (offset < 0 || offset > controller.Size) throw new InvalidDataException("Agent returned an invalid update resume offset.");
            progress?.Report(new("transferring", offset, controller.Size));
            await using (var input = File.Open(controller.Path, FileMode.Open, FileAccess.Read, FileShare.Read))
            {
                input.Position = offset;
                if (begin.TryGetProperty("bulkTransfer", out var bulk) && bulk.ValueKind == JsonValueKind.True)
                {
                    await client.TransferUpdateAsync(transactionId, input, controller.Size, progress, ct);
                    offset = controller.Size;
                }
                byte[] buffer = new byte[512 * 1024];
                while (offset < input.Length)
                {
                    int count = await input.ReadAsync(buffer.AsMemory(0, (int)Math.Min(buffer.Length, input.Length - offset)), ct);
                    if (count == 0) throw new EndOfStreamException("Controller executable changed while transferring.");
                    var result = RemoteClient.Require(await client.SendUpdateAsync("update.chunk.binary", new { transactionId, offset, count }, ct, seconds: 60, binaryChunk: buffer.AsMemory(0, count)));
                    long acknowledged = result.Long("offset");
                    if (acknowledged != offset + count)
                        throw new InvalidDataException("Agent returned an invalid acknowledged update offset.");
                    offset = acknowledged;
                    input.Position = offset;
                    progress?.Report(new("transferring", offset, controller.Size));
                }
            }
            progress?.Report(new("verifying", controller.Size, controller.Size));
            await StageTransferredAgentAsync(client, transactionId, ct);
            return RemoteClient.Require(await client.SendUpdateAsync("update.commit", new { transactionId }, ct, seconds: 60));
        }
        finally
        {
            await client.CloseUpdateChannelAsync().ConfigureAwait(false);
        }
    }

    public static async Task<AgentSynchronizationResult> SynchronizeAgentAsync(
        RemoteClient client,
        ExecutableSnapshot controller,
        JsonElement snapshot,
        CancellationToken ct,
        IProgress<AgentUpdateProgress>? progress = null)
    {
        var agent = ValidatedAgent(controller, snapshot);
        if (IsExact(controller, agent))
        {
            RemoteClient.Require(await client.CallAsync("update.confirm", new { sha256 = controller.Sha256 }, ct, seconds: 30));
            progress?.Report(new("finalizing", controller.Size, controller.Size));
            RemoteClient.Require(await client.CallAsync("platform.ensureCurrent", ct: ct, seconds: SupportOperationTimeouts.ServiceRefreshSeconds));
            progress?.Report(new("complete", controller.Size, controller.Size));
            return new(true, false, controller, agent, null, "Agent executable is current and protected support was verified on the same release.");
        }

        string transactionId = controller.Sha256[..32].ToLowerInvariant();
        var commit = await TransferAndCommitAsync(client, controller, snapshot, ct, progress);
        try
        {
            progress?.Report(new("restarting", controller.Size, controller.Size));
            string ticket = commit.Str("reconnectTicket");
            DateTimeOffset expires = commit.GetProperty("reconnectExpiresUtc").GetDateTimeOffset();
            DateTimeOffset planned = commit.GetProperty("plannedDisconnectDeadlineUtc").GetDateTimeOffset();

            JsonElement resumed = default;
            Exception? lastError = null;
            while (DateTimeOffset.UtcNow < expires)
            {
                ct.ThrowIfCancellationRequested();
                try
                {
                    resumed = RemoteClient.Require(await client.CallAsync("update.resume", new { transactionId, ticket }, ct, seconds: 10));
                    break;
                }
                catch (Exception ex) when (ex is IOException or System.Net.Sockets.SocketException or InvalidOperationException or OperationCanceledException && !ct.IsCancellationRequested)
                {
                    lastError = ex;
                    await Task.Delay(750, ct);
                }
            }
            if (resumed.ValueKind == JsonValueKind.Undefined)
                throw new IOException("Updated agent did not reconnect before the authenticated ticket expired.", lastError);

            progress?.Report(new("finalizing", controller.Size, controller.Size));
            JsonElement health = default;
            Exception? healthReconnectError = null;
            while (DateTimeOffset.UtcNow < expires)
            {
                ct.ThrowIfCancellationRequested();
                try
                {
                    // The startup-health process can disappear and be replaced by the
                    // restored executable. Present the same bounded ticket to whichever
                    // verified process is currently listening before asking for health.
                    RemoteClient.Require(await client.CallAsync("update.resume", new { transactionId, ticket }, ct, seconds: 10));
                    var candidateHealth = RemoteClient.Require(await client.CallAsync("update.health", new { transactionId, ticket }, ct, seconds: 45));
                    if (candidateHealth.TryGetProperty("ready", out var ready) && ready.GetBoolean())
                    {
                        health = candidateHealth;
                        break;
                    }
                }
                catch (Exception ex) when (IsTransientReconnectFailure(ex, ct)) { healthReconnectError = ex; }
                await Task.Delay(500, ct);
            }
            if (health.ValueKind == JsonValueKind.Undefined)
                throw new IOException("Updated agent did not complete startup health before the authenticated reconnect ticket expired.", healthReconnectError);
            if (!UpdatePolicy.FixedHexEquals(health.Str("actualRunningSha256"), controller.Sha256))
                throw new InvalidOperationException("Agent rolled back or relaunched bytes that differ from the controller executable.");
            var finalSnapshot = RemoteClient.Require(await client.CallAsync("update.snapshot", ct: ct, seconds: 30));
            agent = finalSnapshot.GetProperty("agent").Deserialize<ExecutableSnapshot>(Json.Options) ?? throw new InvalidDataException("Updated agent did not return an executable snapshot.");
            UpdatePolicy.RequireExactControllerBinary(controller, agent);
            RequireMatchingService(controller, finalSnapshot);
            try
            {
                RemoteClient.Require(await client.CallAsync("update.confirm", new { sha256 = controller.Sha256, transactionId, ticket }, ct, seconds: 45));
            }
            catch (Exception ex) when (IsTransientReconnectFailure(ex, ct))
            {
                // A lost acknowledgement does not authorize either another install or a rollback.
                var observed = RemoteClient.Require(await client.CallAsync("update.snapshot", ct: ct, seconds: 30));
                RequireCommittedSnapshot(controller, transactionId, observed);
            }
            await client.CloseHeartbeatChannelAsync().ConfigureAwait(false);
            client.RestoringLanAfterUpdate = !client.DirectOnly && client.Connection.RelayUrl.Length > 0;
            progress?.Report(new("complete", controller.Size, controller.Size));
            return new(false, true, controller, agent, planned, "Agent and protected support replaced, relaunched, health-checked, and confirmed on the controller's current release.");
        }
        finally
        {
            await client.CloseUpdateChannelAsync().ConfigureAwait(false);
        }
    }

    private static bool IsExact(ExecutableSnapshot left, ExecutableSnapshot right) =>
        left.Size == right.Size && UpdatePolicy.FixedHexEquals(left.Sha256, right.Sha256);

    internal static bool DesktopReady(JsonElement heartbeat, ExecutableSnapshot agent) =>
        UpdatePolicy.FixedHexEquals(heartbeat.Str("agentBinarySha256"), agent.Sha256) &&
        heartbeat.TryGetProperty("maintenance", out var maintenance) && maintenance.ValueKind == JsonValueKind.Object &&
        maintenance.TryGetProperty("inputReady", out var ready) && ready.ValueKind == JsonValueKind.True;

    internal static bool AlreadyRolledBack(JsonElement snapshot, ExecutableSnapshot controller) =>
        snapshot.TryGetProperty("transaction", out var previous) && previous.ValueKind == JsonValueKind.Object &&
        previous.Str("state") == nameof(UpdateTransactionState.RolledBack) &&
        previous.TryGetProperty("candidate", out var candidate) && UpdatePolicy.FixedHexEquals(candidate.Str("sha256"), controller.Sha256);

    internal static void RequireSafeTransition(ExecutableSnapshot controller, ExecutableSnapshot agent, JsonElement snapshot)
    {
        if (snapshot.TryGetProperty("independentUpdater", out var managed) && managed.ValueKind == JsonValueKind.True)
            throw new InvalidOperationException("Waiting for the independent Windows updater to install the published release.");
        UpdatePolicy.RequirePinnedPublisher(agent, controller.SignerThumbprint);
        if (UpdatePolicy.ReleaseVersion(agent.FileVersion) < new Version(0, 9, 5, 0) ||
            !snapshot.TryGetProperty("serviceVersion", out var version) ||
            UpdatePolicy.ReleaseVersion(version.GetString()) != UpdatePolicy.ReleaseVersion(agent.FileVersion))
            throw new InvalidOperationException("Use the signed installer on this PC first. Its previous application and service must both support device authentication for automatic rollback.");
        if (snapshot.TryGetProperty("signedOut", out var signedOut) && signedOut.ValueKind == JsonValueKind.True)
            throw new InvalidOperationException("Sign in to Windows before updating this computer.");
    }

    private static void RequireMatchingService(ExecutableSnapshot controller, JsonElement snapshot)
    {
        if (!snapshot.GetProperty("platform").GetProperty("available").GetBoolean() ||
            UpdatePolicy.ReleaseVersion(snapshot.Str("serviceVersion")) != UpdatePolicy.ReleaseVersion(controller.FileVersion))
            throw new InvalidOperationException("The replacement service did not pass verification.");
    }

    internal static void RequireCommittedSnapshot(ExecutableSnapshot controller, string transactionId, JsonElement snapshot)
    {
        var agent = ValidatedAgent(controller, snapshot);
        UpdatePolicy.RequireExactControllerBinary(controller, agent);
        UpdatePolicy.RequirePinnedPublisher(agent, controller.SignerThumbprint);
        RequireMatchingService(controller, snapshot);
        var transaction = snapshot.GetProperty("transaction");
        if (transaction.Str("transactionId") != transactionId || transaction.Str("state") != nameof(UpdateTransactionState.Completed) ||
            transaction.GetProperty("active").GetBoolean())
            throw new InvalidOperationException("The committed update could not be verified.");
    }

    internal static bool IsTransientReconnectFailure(Exception error, CancellationToken caller) =>
        error is IOException or System.Net.Sockets.SocketException or System.Security.Authentication.AuthenticationException ||
        error is OperationCanceledException && !caller.IsCancellationRequested;

    internal static void RequireUpdatePlatform(JsonElement snapshot)
    {
        if (snapshot.TryGetProperty("platform", out var value) &&
            value.Deserialize<SupportPlatformStatus>(Json.Options) is { Available: false } platform)
            throw new InvalidOperationException(platform.Message);
    }

    private static async Task StageTransferredAgentAsync(RemoteClient client, string transactionId, CancellationToken ct)
    {
        for (int attempt = 0; ; attempt++)
        {
            try
            {
                RemoteClient.Require(await client.SendUpdateAsync("update.stage", new { transactionId }, ct,
                    seconds: SupportOperationTimeouts.UpdateStageSeconds));
                return;
            }
            catch (Exception ex) when (attempt == 0 && !ct.IsCancellationRequested && IsRetryableStageFailure(ex))
            {
                await client.CloseUpdateChannelAsync().ConfigureAwait(false);
            }
        }
    }

    internal static bool IsRetryableStageFailure(Exception ex) => ex switch
    {
        OperationCanceledException => true,
        IOException => true,
        RemoteOperationException remote => remote.Code == "update_cancelled" ||
            remote.Message.Contains("broker_cancelled", StringComparison.OrdinalIgnoreCase),
        _ => false
    };
}
