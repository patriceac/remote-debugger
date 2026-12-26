using System.IO.Pipes;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed record MaintenanceSessionStatus(
    bool Active,
    bool BrokerAvailable,
    bool RequiresProvisioning,
    string Message,
    string? LeaseId = null,
    bool InputReady = false);

/// <summary>
/// Maintains a process-bound lease for Remote Debugger service readiness and refresh.
/// </summary>
public sealed class MaintenanceSession(string root) : IDisposable
{
    private readonly string dataRoot = Path.GetFullPath(root);
    private readonly SemaphoreSlim gate = new(1, 1);
    private readonly object stateLock = new();
    private NamedPipeClientStream? pipe;
    private readonly CancellationTokenSource lifetime = new();
    private MaintenanceSessionStatus status = new(false, false, true, "Remote Debugger service maintenance has not started.");
    private int enabled = 1;
    private int disposed;

    public const string DisabledMessage = "Receiving support is disabled on this device.";
    public bool Enabled => Volatile.Read(ref enabled) != 0;
    public MaintenanceSessionStatus CurrentStatus => Volatile.Read(ref status);
    public object Status => Enabled && !WindowsAdmin.ReceiverIsAdministrator()
        ? new MaintenanceSessionStatus(false, CurrentStatus.BrokerAvailable, false, WindowsAdmin.Required)
        : CurrentStatus with { InputReady = Enabled && !UnattendedSupport.IsWorker && DesktopCapture.UserDesktopIsActive };

    internal async Task PrepareAsync(CancellationToken ct)
    {
        if (!Enabled || Volatile.Read(ref disposed) != 0) return;
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct, lifetime.Token);
        deadline.CancelAfter(TimeSpan.FromSeconds(SupportOperationTimeouts.PlatformStatusRoundTripSeconds));
        await StartAsync(deadline.Token);
    }

    public void SetEnabled(bool value)
    {
        Volatile.Write(ref enabled, value ? 1 : 0);
        if (!value)
        {
            DisposePipe();
            return;
        }

        lock (stateLock)
        {
            if (Volatile.Read(ref disposed) == 0 && pipe is null)
                Volatile.Write(ref status, new(false, CurrentStatus.BrokerAvailable, CurrentStatus.RequiresProvisioning,
                    "Checking Remote Debugger service readiness."));
        }
    }

    public async Task StartAsync(CancellationToken ct)
    {
        ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
        await gate.WaitAsync(ct);
        try
        {
            ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
            if (!Enabled)
            {
                SetDisabledStatus();
                return;
            }
            if (!WindowsAdmin.CurrentUserIsAdministrator())
            {
                DisposePipe();
                Volatile.Write(ref status, new(false, false, false, WindowsAdmin.Required));
                return;
            }
            if (pipe is { IsConnected: true }) return;
            DisposePipe();
            using var connect = CancellationTokenSource.CreateLinkedTokenSource(ct, lifetime.Token);
            connect.CancelAfter(TimeSpan.FromSeconds(SupportOperationTimeouts.PlatformStatusRoundTripSeconds));
            var candidate = await SupportPlatform.OpenBrokerPipeAsync(connect.Token);
            try
            {
                string id = Guid.NewGuid().ToString();
                await Wire.WriteAsync(candidate, new Request(id, "", "maintenance.open", Json.Element(new { dataRoot })), connect.Token);
                var reply = await Wire.ReadAsync<Reply>(candidate, connect.Token);
                var data = RemoteClient.Require(reply);
                // Verify broker compatibility without opening an elevated input channel.
                _ = await ReadInputCapabilityAsync(data, SupportPlatform.GetStatusAsync, connect.Token);
                lock (stateLock)
                {
                    ObjectDisposedException.ThrowIf(Volatile.Read(ref disposed) != 0, this);
                    connect.Token.ThrowIfCancellationRequested();
                    if (!Enabled)
                    {
                        candidate.Dispose();
                        SetDisabledStatus();
                        return;
                    }
                    pipe = candidate;
                    Volatile.Write(ref status, new(true, true, false,
                        "Remote Debugger service maintenance is ready.", data.Str("leaseId")));
                }
            }
            catch { candidate.Dispose(); throw; }
        }
        catch (Exception ex)
        {
            lock (stateLock)
            {
                if (Enabled && Volatile.Read(ref disposed) == 0 && !ct.IsCancellationRequested)
                    Volatile.Write(ref status, CurrentStatus with { Active = false, Message = ex.Message, LeaseId = null });
            }
            throw;
        }
        finally { gate.Release(); }
    }

    internal static async Task<bool> ReadInputCapabilityAsync(System.Text.Json.JsonElement opened,
        Func<CancellationToken, Task<SupportPlatformStatus>> legacyStatus, CancellationToken ct)
    {
        if (opened.TryGetProperty("protocolVersion", out var protocol))
        {
            if (protocol.GetInt32() != SupportPlatformPaths.ProtocolVersion)
                throw new InvalidOperationException("The support service protocol is incompatible with this application.");
            return opened.TryGetProperty("interactiveInput", out var input) && input.GetBoolean();
        }
        // Older installed brokers do not include capabilities in maintenance.open.
        var status = await legacyStatus(ct);
        if (!status.Available) throw new InvalidOperationException(status.Message);
        return status.InteractiveInputAvailable;
    }

    internal async Task<string> QueueSupportRefreshAsync(CancellationToken ct, string? transactionId = null)
    {
        string signals = Path.Combine(dataRoot, "support-refresh");
        Directory.CreateDirectory(signals);
        string signalPath = Path.Combine(signals, Guid.NewGuid().ToString("N") + ".ready");
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct, lifetime.Token);
        timeout.CancelAfter(TimeSpan.FromSeconds(30));
        using var refreshPipe = await SupportPlatform.OpenBrokerPipeAsync(timeout.Token);
        string openId = Guid.NewGuid().ToString();
        await Wire.WriteAsync(refreshPipe, new Request(openId, "", "maintenance.open", Json.Element(new { dataRoot })), timeout.Token);
        _ = RemoteClient.Require(await Wire.ReadAsync<Reply>(refreshPipe, timeout.Token));
        string commandId = Guid.NewGuid().ToString();
        var command = new Request(commandId, "", "maintenance.command", Json.Element(new
        {
            file = SupportPlatformPaths.ApplicationExecutable,
            arguments = transactionId == null ? new[] { "--support-refresh-launch", signalPath }
                : new[] { "--support-refresh-launch", signalPath, transactionId }
        }), 30);
        MaintenanceLease.ValidateCommand(command);
        await Wire.WriteAsync(refreshPipe, command, timeout.Token);
        var result = RemoteClient.Require(await Wire.ReadAsync<Reply>(refreshPipe, timeout.Token));
        if (result.Int("exitCode", -1) != 0)
            throw new InvalidOperationException("The protected support refresh worker did not start.");
        return signalPath;
    }

    public void End() => DisposePipe();
    internal void ResetBroker() => DisposePipe();

    private void SetDisabledStatus()
    {
        lock (stateLock)
        {
            if (Volatile.Read(ref disposed) == 0)
                Volatile.Write(ref status, new(false, CurrentStatus.BrokerAvailable, CurrentStatus.RequiresProvisioning, DisabledMessage));
        }
    }

    private void DisposePipe()
    {
        NamedPipeClientStream? current;
        lock (stateLock)
        {
            current = pipe;
            pipe = null;
            if (Volatile.Read(ref disposed) == 0)
                Volatile.Write(ref status, new(false, CurrentStatus.BrokerAvailable, CurrentStatus.RequiresProvisioning,
                    Enabled ? "Remote Debugger service maintenance ended." : DisabledMessage));
        }
        try { current?.Dispose(); } catch { }
    }

    public void Dispose()
    {
        NamedPipeClientStream? current;
        lock (stateLock)
        {
            if (Interlocked.Exchange(ref disposed, 1) != 0) return;
            current = pipe;
            pipe = null;
            Volatile.Write(ref status, new(false, false, false, "Remote Debugger service maintenance ended with the agent session."));
        }

        // Cancellation and pipe closure interrupt in-flight calls. The semaphore
        // and token source remain owned by this object until it is collected so
        // continuations that already passed their initial disposal check can
        // finish without touching synchronization primitives that were torn down.
        try { lifetime.Cancel(); } catch (ObjectDisposedException) { }
        try { current?.Dispose(); } catch { }
    }
}
