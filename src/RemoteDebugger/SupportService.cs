using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.ServiceProcess;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal readonly record struct SupportSessionChange(SessionChangeReason Reason, int SessionId);

internal static class SupportService
{
    public static int Run()
    {
        if (Environment.UserInteractive) return 3;
#if RD_NATIVE_DESKTOP
        if (!NativeStandby.Installed || !string.Equals(Environment.ProcessPath,
            SupportPlatformPaths.ServiceExecutable, StringComparison.OrdinalIgnoreCase)) return 3;
        var image = NativeSupportBroker.Module;
        UsingNativeBroker = true;
        var run = Marshal.GetDelegateForFunctionPointer<Dispatcher>(NativeLibrary.GetExport(image, "rd_support_run"));
        var lifetime = new BrokerLifetime();
        // The delegate and its state stay rooted for the blocking SCM dispatch.
        return run(lifetime.Handle);
#else
        ServiceBase.Run(new WindowsSupportService());
        return 0;
#endif
    }

#if RD_NATIVE_DESKTOP
    internal static bool UsingNativeBroker { get; private set; }
    internal enum Control
    {
        Start = 1, ClearWan, RecoverPower, Listen, Supervise, Standby, Background,
        ResetShares, Session, PowerSession, Probe, KeepActive, Park, NotifyShutdown,
        Cancel, Drain, StopPower, StopWorkers, StopUpdates, Release
    }
    private delegate int ControlHandler(Control action, SessionChangeReason reason, int id);
    private delegate int Dispatcher(ControlHandler handler);
#endif

    private sealed class BrokerLifetime
    {
        private CancellationTokenSource? lifetime;
        private SupportBrokerHost? host;

#if RD_NATIVE_DESKTOP
        public int Handle(Control action, SessionChangeReason reason, int id)
        {
            try
            {
                switch (action)
                {
                    case Control.Start: Start(); break;
                    case Control.Cancel: lifetime?.Cancel(); break;
                    case Control.Release:
                        lifetime?.Dispose();
                        host = null;
                        lifetime = null;
                        break;
                    default: return host!.Apply(action, reason, id);
                }
                return 0;
            }
            catch (Exception ex)
            {
                // Managed exceptions must never cross the Windows control callback.
                System.Diagnostics.Trace.WriteLine($"Support {action} failed: {ex.GetType().Name}");
                return -1;
            }
        }
#endif

        public SupportBrokerHost Start()
        {
            lifetime = new CancellationTokenSource();
            host = new SupportBrokerHost(lifetime.Token);
#if !RD_NATIVE_DESKTOP
            host.Start();
#endif
            return host;
        }

#if !RD_NATIVE_DESKTOP
        public void SessionChanged(SupportSessionChange change) => host?.SessionChanged(change);

        public void Stop(bool windowsShutdown)
        {
            if (windowsShutdown) host?.NotifySystemShutdown();
            lifetime?.Cancel();
            host?.Dispose(windowsShutdown);
            lifetime?.Dispose();
            host = null;
            lifetime = null;
        }
#endif
    }

#if !RD_NATIVE_DESKTOP
    private sealed class WindowsSupportService : ServiceBase
    {
        private readonly BrokerLifetime broker = new();
        public WindowsSupportService()
        {
            ServiceName = SupportPlatformPaths.ServiceName;
            CanStop = CanShutdown = CanHandleSessionChangeEvent = AutoLog = true;
        }

        protected override void OnStart(string[] args)
        {
            var host = broker.Start();
            if (NativeStandby.Installed) _ = host.ReturnToStandbyAsync(Stop);
        }
        protected override void OnStop() => broker.Stop(false);
        protected override void OnShutdown() => broker.Stop(true);
        protected override void OnSessionChange(SessionChangeDescription change) =>
            broker.SessionChanged(new(change.Reason, change.SessionId));
    }
#endif
}

internal sealed partial class SupportBrokerHost
#if !RD_NATIVE_DESKTOP
    : IDisposable
#endif
{
    private readonly CancellationToken lifetime;
    private readonly SupportConfiguration configuration;
    private readonly PrivilegedUpdateManager updates;
    private readonly PrivilegedPowerManager power;
    private readonly UnattendedSupportHost unattended;
    private readonly ConsoleShareBroker shares = new();
#if !RD_NATIVE_DESKTOP
    private readonly SemaphoreSlim clients = new(16, 16);
    private int sessionGeneration;
    private int Generation => Volatile.Read(ref sessionGeneration);
    private int disposed;
#else
    private static ulong Generation => NativeSupportBroker.Generation();
    private volatile Task delivery = Task.CompletedTask;
#endif
    private Task? server;

    public SupportBrokerHost(CancellationToken lifetime)
    {
        this.lifetime = lifetime;
        configuration = JsonSerializer.Deserialize<SupportConfiguration>(File.ReadAllText(SupportPlatformPaths.ConfigurationPath), Json.Options)
            ?? throw new InvalidDataException("Support service configuration is empty.");
        if (configuration.ProtocolVersion != SupportPlatformPaths.ProtocolVersion)
            throw new InvalidDataException("Support service configuration protocol is incompatible.");
        if (!string.Equals(Path.GetFullPath(Environment.ProcessPath!), Path.GetFullPath(SupportPlatformPaths.ServiceExecutable), StringComparison.OrdinalIgnoreCase))
            throw new UnauthorizedAccessException("Support service executable is not running from its protected provisioned path.");
        unattended = new UnattendedSupportHost(configuration, lifetime, shares);
        unattended.Initialize();
        FinalizeUnattendedProfile();
        updates = new PrivilegedUpdateManager(configuration, lifetime, unattended.LaunchReplacement);
        unattended.UpdateActive = () => updates.HasActiveWork;
        power = new PrivilegedPowerManager(configuration, lifetime, () => unattended.Enabled);
        unattended.ReturningRestart = power.ReturningRestart;
        unattended.ReturnedRestart = power.ReturnedRestart;
    }

#if !RD_NATIVE_DESKTOP
    public void Start()
    {
        WanFirewall.Remove(); // Prune a lease left by a previous service crash.
        power.Start();
        server = Task.Run(AcceptAsync);
        unattended.Start();
        if (NativeStandby.Installed) _ = Task.Run(() => NativeStandby.ListenAsync(unattended, lifetime), lifetime);
        _ = Task.Run(AfterServiceStartAsync, lifetime);
    }
#else
    internal int Apply(SupportService.Control action, SessionChangeReason reason, int id)
    {
        switch (action)
        {
            case SupportService.Control.ClearWan: WanFirewall.Remove(); break;
            case SupportService.Control.RecoverPower: power.Start(); break;
            case SupportService.Control.Listen:
                server = NativeSupportBroker.Start(configuration, unattended, DispatchAsync, lifetime);
                break;
            case SupportService.Control.Supervise: server = Task.WhenAll(server!, unattended.Start()); break;
            case SupportService.Control.Standby:
                server = Task.WhenAll(server!, NativeSupportBroker.ListenStandby(unattended, lifetime));
                break;
            case SupportService.Control.Background: _ = Task.Run(AfterServiceStartAsync, lifetime); break;
            case SupportService.Control.ResetShares: shares.Reset(); break;
            case SupportService.Control.Session: unattended.NoteSessionChange(new(reason, id)); break;
            case SupportService.Control.PowerSession: power.SessionChanged(new(reason, id)); break;
            case SupportService.Control.Probe: return ReadStartupFact((Fact)id);
            case SupportService.Control.KeepActive: unattended.KeepActive(); break;
            case SupportService.Control.Park: return unattended.TryPark() ? 1 : 0;
            case SupportService.Control.NotifyShutdown: NotifySystemShutdown(); break;
            case SupportService.Control.Drain: Drain(); break;
            case SupportService.Control.StopPower: power.Stop(windowsShutdown: id == 1); break;
            case SupportService.Control.StopWorkers: unattended.Dispose(); break;
            case SupportService.Control.StopUpdates: updates.Dispose(); break;
            default: return -1;
        }
        return 0;
    }
#endif

#if !RD_NATIVE_DESKTOP
    private bool Busy => updates.HasActiveWork || power.RestartPending ||
        File.Exists(Path.Combine(SupportPlatformPaths.StateDirectory, "power-operation.json")) ||
        UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending) || SoftwareDelivery.Active || NativeStandby.Busy;

    // Let SCM unload this session-only process once the Rust receiver is
    // healthy. Recheck work immediately before stopping, including reconnects.
    internal bool TryReturnToStandby()
    {
        if (Busy)
        {
            unattended.KeepActive();
            return false;
        }
        return unattended.TryPark();
    }

    internal async Task ReturnToStandbyAsync(Action stop)
    {
        while (!lifetime.IsCancellationRequested)
        {
            await Task.Delay(TimeSpan.FromSeconds(2), lifetime).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            if (lifetime.IsCancellationRequested) return;
            if (TryReturnToStandby()) { stop(); return; }
        }
    }

    private async Task AfterServiceStartAsync()
    {
        // Both the installer and the feed start this service before committing the new files.
        while (UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending)) await Task.Delay(1000, lifetime);
        if (lifetime.IsCancellationRequested) return;
        EnsureQueryAccess();
        EnsureApplicationAccess();
        RuntimeCache.AfterCommit();
        MigrateUpdater();
        _ = Task.Run(() => SoftwareDelivery.ListenAsync(configuration, lifetime), lifetime);
        await UpdaterEnrollment.StartMachineAsync(configuration, MachineEnrollmentIdentity, lifetime);
        if (UpdaterEnrollment.Ready && File.Exists(WindowsFeed.Enrolled)) await MachineUpdateCheck.ListenAsync(lifetime);
    }
#endif

    private static void EnsureQueryAccess()
    {
        try { SupportInstaller.EnsureInteractiveQueryAccess(); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Service query access deferred: " + ex.GetType().Name); }
    }

    private void EnsureApplicationAccess()
    {
        // A feed swap can replace the app's explicit ACL. Fix it before any user's shortcut needs it.
        try { using var image = ConsoleShareBroker.OpenInteractiveApplication(configuration.PublisherThumbprint); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Application launch access deferred: " + ex.GetType().Name); }
    }

    private void MigrateUpdater()
    {
        try { SupportInstaller.MigrateUpdater(configuration, lifetime); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Updater migration deferred: " + ex.GetType().Name); }
    }

    private string? MachineEnrollmentIdentity() => UpdaterEnrollment.EligibleIdentity(UnattendedSupport.Root, unattended.Enabled);

#if !RD_NATIVE_DESKTOP
    internal void SessionChanged(SupportSessionChange change)
    {
        Interlocked.Increment(ref sessionGeneration);
        unattended.NoteSessionChange(change);
        shares.Reset();
        power.SessionChanged(change);
    }
#endif

    internal bool NotifySystemShutdown(VerifiedProcessIdentity? desktop = null) =>
        !power.RestartPending && unattended.NotifyShutdown(desktop);

#if !RD_NATIVE_DESKTOP
    private async Task AcceptAsync()
    {
        var security = SupportPipeSecurity.Create(configuration.RegisteredUserSid);
        try
        {
            while (!lifetime.IsCancellationRequested)
            {
                await clients.WaitAsync(lifetime);
                NamedPipeServerStream pipe;
                try
                {
                    pipe = NamedPipeServerStreamAcl.Create(SupportPlatformPaths.PipeName, PipeDirection.InOut, 16,
                        PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 0, 0, security);
                    await pipe.WaitForConnectionAsync(lifetime);
                }
                catch
                {
                    clients.Release();
                    throw;
                }
                _ = HandleAsync(pipe);
            }
        }
        catch (OperationCanceledException) when (lifetime.IsCancellationRequested) { }
    }

    private async Task HandleAsync(NamedPipeServerStream pipe)
    {
        string? requestId = null;
        using (pipe)
        {
            try
            {
                var caller = SupportPipeIdentity.VerifyClient(pipe, configuration, unattended.Owns);
                if (NativeStandby.Installed && caller.SessionId > 0 && !unattended.Owns(caller))
                    unattended.NoteWorkspace(caller);
                using var requestTimeout = CancellationTokenSource.CreateLinkedTokenSource(lifetime);
                while (true)
                {
                    requestTimeout.CancelAfter(TimeSpan.FromSeconds(35));
                    var request = await Wire.ReadAsync<Request>(pipe, requestTimeout.Token);
                    requestId = request.Id;
                    var reply = await DispatchAsync(pipe, caller, request, requestTimeout);
                    if (reply == null) return;
                    await Wire.WriteAsync(pipe, reply, requestTimeout.Token);
                    if (!reply.KeepAlive) return;
                }
            }
            catch (Exception ex) when (ex is ArgumentException or InvalidDataException or InvalidOperationException or UnauthorizedAccessException or IOException or OperationCanceledException or System.ComponentModel.Win32Exception)
            {
                try
                {
                    string code = ex switch
                    {
                        UnauthorizedAccessException => "broker_identity_rejected",
                        OperationCanceledException => "broker_cancelled",
                        ArgumentException or InvalidDataException => "broker_invalid_request",
                        _ => "broker_operation_failed"
                    };
                    await Wire.WriteAsync(pipe, Reply.Failure(requestId ?? Guid.NewGuid().ToString(), code, ex.Message), CancellationToken.None);
                }
                catch { }
            }
            finally
            {
                clients.Release();
            }
        }
    }

#endif
    private async Task<Reply?> DispatchAsync(NamedPipeServerStream pipe, VerifiedProcessIdentity caller,
        Request request, CancellationTokenSource requestTimeout
#if RD_NATIVE_DESKTOP
        , Action<NativeSupportBroker.Refresh> restrict
#endif
        )
    {
        if (!Guid.TryParse(request.Id, out _)) throw new ArgumentException("Broker request id must be a UUID.");
#if RD_NATIVE_DESKTOP
        BrokerJob job = NativeSupportBroker.Route(request, caller, unattended, out bool keepAlive, requestTimeout);
#else
        if (caller.SessionId == 0 && !WindowsAdmin.IsInstallationTask(request.Operation) &&
            request.Operation is not ("unattended.attach" or "update.status" or "updater.checkNow" or "console.share" or "console.forget"))
            throw new UnauthorizedAccessException("Machine presence cannot perform privileged operations.");
        if (unattended.IsLockScreenWorker(caller) && request.Operation != "unattended.attach" &&
            (!unattended.IsCurrentSignInHelper(caller) || request.Operation is not
            ("update.status" or "updater.checkNow" or "unattended.secureAttention")))
            throw new UnauthorizedAccessException("This connection is limited to Windows sign-in.");
        BrokerJob job = BrokerJobs.Resolve(request.Operation);
        bool worker = unattended.Owns(caller);
        if (job == BrokerJob.FirewallWanOpen && worker)
            throw new UnauthorizedAccessException("Automatic WAN requires an interactive agent.");
        if (job switch
        {
            BrokerJob.UnattendedShutdown or BrokerJob.UpdaterPrepare or BrokerJob.UpdaterEnrolled => worker,
            BrokerJob.ConsoleShare => caller.SessionId != 0 || !unattended.Enabled || !worker,
            BrokerJob.ConsoleForget => caller.SessionId != 0 || !worker,
            BrokerJob.UnattendedSecureAttention or BrokerJob.PowerAbandonRestart => !worker,
            BrokerJob.UpdaterCheckNow => caller.SessionId == 0 && (!unattended.Enabled || !worker),
            _ => false
        }) throw new ArgumentException("Unsupported privileged broker operation.");
        bool keepAlive = request.KeepAlive && request.Operation != "update.arm";
        requestTimeout.CancelAfter(request.Operation switch
        {
            "update.stage" => TimeSpan.FromSeconds(SupportOperationTimeouts.UpdateStageSeconds),
            "update.arm" => TimeSpan.FromMinutes(1),
            "platform.status" => TimeSpan.FromSeconds(SupportOperationTimeouts.PlatformStatusExecutionSeconds),
            "firewall.ensure" => TimeSpan.FromSeconds(SupportOperationTimeouts.FirewallEnsureExecutionSeconds),
            _ => TimeSpan.FromSeconds(35)
        });
#endif
        if (job == BrokerJob.FirewallWanOpen)
        {
            await WanFirewall.ServeAsync(pipe, request, configuration.RegisteredApplicationPath, lifetime);
            return null;
        }
        if (job == BrokerJob.MaintenanceOpen)
        {
            var lease = caller.CreateLease();
            lease.Validate();
            var opened = Reply.Success(request.Id, new { active = true, leaseId = lease.LeaseId,
                processId = lease.ProcessId, sessionId = lease.SessionId,
                protocolVersion = SupportPlatformPaths.ProtocolVersion, interactiveInput = false });
#if RD_NATIVE_DESKTOP
            restrict(command => RefreshAsync(pipe, lease, command));
            return opened;
#else
            await Wire.WriteAsync(pipe, opened, requestTimeout.Token);
            await ServeMaintenanceAsync(pipe, lease, lifetime);
            return null;
#endif
        }

        object result = job switch
        {
            BrokerJob.UnattendedConfigure => unattended.Configure(caller, request.Args),
            BrokerJob.UnattendedClaim => unattended.Claim(caller),
            BrokerJob.UnattendedDesktopStatus => unattended.DesktopStatus(caller, request.Args.Str("pipe")),
            BrokerJob.UnattendedReleaseDesktop => unattended.ReleaseDesktop(caller,
                request.Args.TryGetProperty("end", out var end) && end.ValueKind == JsonValueKind.True),
            BrokerJob.UnattendedAttach => await unattended.AttachAsync(caller, request.Args, requestTimeout.Token),
            BrokerJob.UnattendedShutdown =>
                NotifySystemShutdown(caller),
            BrokerJob.ConsoleShare =>
                await shares.PrepareAsync(caller, configuration, request.Args.Str("controller"),
                    request.Args.TryGetProperty("windows", out var windows) && windows.ValueKind == JsonValueKind.True
                        ? unattended.SharingScope : null, requestTimeout.Token),
            BrokerJob.ConsoleForget => shares.Reset(),
            BrokerJob.MaintenanceVerifyRD or BrokerJob.MaintenanceRepairRD => await MaintainInstallationAsync(caller, request, requestTimeout.Token),
            BrokerJob.UnattendedSecureAttention => SendSecureAttention(pipe),
            BrokerJob.PlatformStatus => await GetStatusAsync(caller, requestTimeout.Token),
            BrokerJob.UpdaterPrepare => MachineEnrollmentIdentity() != null
                ? new { machineManaged = true } : SupportInstaller.PrepareUpdater(configuration, null),
            BrokerJob.UpdaterEnrolled => SupportInstaller.PrepareUpdater(configuration, request.Args.Str("updater")),
#if RD_NATIVE_DESKTOP
            BrokerJob.UpdaterCheckNow => CheckForUpdatesNow(),
#else
            BrokerJob.UpdaterCheckNow => SupportInstaller.CheckForUpdatesNow(),
#endif
            BrokerJob.FirewallEnsure => await FirewallManager.EnsureAsync(configuration.RegisteredApplicationPath, requestTimeout.Token),
            BrokerJob.UpdateStage => await updates.StageAsync(caller, request.Args, requestTimeout.Token),
            BrokerJob.UpdateArm => await updates.ArmAsync(caller, request.Args, requestTimeout.Token),
            BrokerJob.UpdateStartupHealthy => await updates.ReportStartupHealthyAsync(caller, request.Args, requestTimeout.Token),
            BrokerJob.UpdateProbe => await updates.ReportRemoteHealthyAsync(caller, request.Args, requestTimeout.Token, commit: false),
            BrokerJob.UpdateRemoteHealthy => await CommitAsync(caller, request.Args, requestTimeout.Token),
            BrokerJob.UpdateStatus => updates.Status(request.Args),
            BrokerJob.UpdateCancel => await updates.CancelAsync(request.Args, requestTimeout.Token),
            BrokerJob.PowerAbandonRestart or BrokerJob.PowerPreflight or BrokerJob.PowerValidateLogin or
                BrokerJob.PowerIssue or BrokerJob.PowerCancel or BrokerJob.PowerReturned => power.Dispatch(caller, request.Operation, request.Args),
            _ => throw new ArgumentException("Unsupported privileged broker operation.")
        };
        return Reply.Success(request.Id, result) with { KeepAlive = keepAlive };
    }

    private async Task<object> MaintainInstallationAsync(VerifiedProcessIdentity caller, Request request, CancellationToken ct)
    {
        // Only fixed installed files. A shared desktop never gets a general command lease.
        bool worker = caller.SessionId == 0;
        var desktop = worker ? shares.SharedDesktop : caller;
        if (desktop == null || request.Args.ValueKind != JsonValueKind.Object || request.Args.EnumerateObject().Any())
            throw new UnauthorizedAccessException();
        void Check()
        {
            ct.ThrowIfCancellationRequested();
            if (updates.HasActiveWork || worker && (!unattended.Enabled || !unattended.Owns(caller) || shares.SharedDesktop != desktop) ||
                ProcessIdentity.Capture(desktop.ProcessId) != desktop || !WindowsAdmin.IsActiveAdministrator(desktop.SessionId, desktop.UserSid))
                throw new UnauthorizedAccessException(WindowsAdmin.Required);
        }
        Check();
        using var updateLock = SupportPlatformPaths.AcquireUpdateLock();
        FileStream OpenInstalled(string path) => InteractiveProcessLauncher.AsConsoleUser(desktop,
            () => File.OpenRead(PrivilegedPathSafety.RequireUnderNonReparseRoot(path, SupportPlatformPaths.ProductDirectory)));
        using var app = OpenInstalled(SupportPlatformPaths.ApplicationExecutable);
        using var service = OpenInstalled(SupportPlatformPaths.ServiceExecutable);
        foreach (var image in new[] { app, service })
            AuthenticodeVerifier.VerifyPinnedTrusted(image.Name, configuration.PublisherThumbprint);
        var hash = await System.Security.Cryptography.SHA256.HashDataAsync(app, ct);
        if (!hash.SequenceEqual(await System.Security.Cryptography.SHA256.HashDataAsync(service, ct)))
            throw new InvalidDataException("RD application and service versions differ. Use the signed updater.");
        Check();
        bool repair = request.Operation == "maintenance.repairRD";
        if (repair)
        {
            InteractiveProcessLauncher.AsConsoleUser(desktop, () =>
            {
                SupportInstaller.EnsureInteractiveQueryAccess();
                using var image = ConsoleShareBroker.OpenInteractiveApplication(configuration.PublisherThumbprint);
                return true;
            });
            Check();
        }
        return new { verified = true, launchAccessChecked = repair };
    }

    private async Task<object> CommitAsync(VerifiedProcessIdentity caller, JsonElement args, CancellationToken ct)
    {
        var decision = await updates.ReportRemoteHealthyAsync(caller, args, ct, commit: true);
        FinalizeUnattendedProfile();
        return decision;
    }

    private void FinalizeUnattendedProfile()
    {
        try { unattended.CommitMigration(); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Unattended cleanup deferred: " + ex.GetType().Name); }
    }

    private async Task<object> GetStatusAsync(VerifiedProcessIdentity caller, CancellationToken ct) => new
    {
        protocolVersion = SupportPlatformPaths.ProtocolVersion,
        registeredApplicationPath = configuration.RegisteredApplicationPath,
        publisherThumbprint = configuration.PublisherThumbprint,
        serviceVersion = configuration.ServiceVersion,
        unattendedSupport = unattended.Enabled,
        interactiveInput = false,
        identityVerified = true,
        processId = caller.ProcessId,
        sessionId = caller.SessionId,
        firewallReady = await FirewallManager.IsReadyAsync(configuration.RegisteredApplicationPath, ct),
        message = "Privileged local support is available for this registered interactive application."
    };

    private static object SendSecureAttention(NamedPipeServerStream pipe)
    {
        SecureAttention.Send(pipe);
        return new { sent = true };
    }

#if !RD_NATIVE_DESKTOP
    private async Task ServeMaintenanceAsync(NamedPipeServerStream pipe, MaintenanceLease lease, CancellationToken lifetime)
    {
        while (!lifetime.IsCancellationRequested && pipe.IsConnected)
        {
            Request request;
            try { request = await Wire.ReadAsync<Request>(pipe, lifetime); }
            catch (Exception ex) when (ex is IOException or OperationCanceledException or ObjectDisposedException) { return; }
            var reply = await RefreshAsync(pipe, lease, request);
            if (reply == null) return;
            try { await Wire.WriteAsync(pipe, reply, lifetime); }
            catch (Exception ex) when (ex is IOException or OperationCanceledException or ObjectDisposedException) { return; }
        }
    }
#endif

    private async Task<Reply?> RefreshAsync(NamedPipeServerStream pipe, MaintenanceLease lease, Request request)
    {
#if RD_NATIVE_DESKTOP
        // The Rust lease handler has already bounded the timeout and validated
        // the argument list. Keep the installation path anchored in this host.
        if (!Guid.TryParse(request.Id, out _))
            return Reply.Failure(request.Id, "maintenance_invalid_request", "Only bounded explicit maintenance commands are accepted.");
        if (request.Args.Str("file") != SupportPlatformPaths.ApplicationExecutable)
            return Reply.Failure(request.Id, "maintenance_invalid_request", "Only a Remote Debugger service refresh is allowed.");
#else
        try
        {
            MaintenanceLease.ValidateCommand(request);
            // Only the installed application can refresh its signed service. No operator commands.
            if (request.Args.Str("file") != SupportPlatformPaths.ApplicationExecutable ||
                request.Args.Strings("arguments") is not (["--support-refresh-launch", _] or ["--support-refresh-launch", _, _]))
                throw new ArgumentException("Only a Remote Debugger service refresh is allowed.");
        }
        catch (ArgumentException ex)
        {
            return Reply.Failure(request.Id, "maintenance_invalid_request", ex.Message);
        }
#endif

        // A lease can outlive a lock or fast user switch. Check the actual console
        // token for every command, including requests from older desktop clients.
        var generation = Generation;
        bool Allowed() => WindowsAdmin.IsActiveAdministrator(lease.SessionId, lease.UserSid) &&
            generation == Generation;
        if (!Allowed())
        {
            return Reply.Failure(request.Id, "administrator_required", WindowsAdmin.Required);
        }
        using var job = CancellationTokenSource.CreateLinkedTokenSource(lifetime);
        job.CancelAfter(TimeSpan.FromSeconds(request.TimeoutSeconds));
        using var disconnectWatch = CancellationTokenSource.CreateLinkedTokenSource(lifetime);
        byte[] marker = new byte[1];
        Task<int> disconnected = pipe.ReadAsync(marker.AsMemory(), disconnectWatch.Token).AsTask();
        Task<object> running = Operations.RunAsync(SupportPlatformPaths.ApplicationExecutable, request.Args.Strings("arguments"), job.Token);
        while (!running.IsCompleted && !disconnected.IsCompleted)
        {
            await Task.WhenAny(running, disconnected, Task.Delay(500, disconnectWatch.Token));
            if (!running.IsCompleted && !Allowed()) { job.Cancel(); break; }
        }
        if (disconnected.IsCompleted)
        {
            job.Cancel();
            try { await running; } catch { }
            return null;
        }
        disconnectWatch.Cancel();
        try { await disconnected; } catch (OperationCanceledException) { }
        Reply reply;
        try { reply = Reply.Success(request.Id, await running); }
        catch (OperationCanceledException) { reply = Reply.Failure(request.Id, "maintenance_cancelled", "Privileged command was cancelled or reached its deadline."); }
        catch (Exception ex) { reply = Reply.Failure(request.Id, "maintenance_failed", ex.Message); }
        return reply;
    }

#if RD_NATIVE_DESKTOP
    private void Drain()
    {
        // Cancellation signals the listener and drains outstanding overlapped I/O.
        try
        {
            if (server != null && !Task.WhenAll(server, delivery).Wait(TimeSpan.FromSeconds(5)))
                System.Diagnostics.Trace.WriteLine("Support operations still draining on shutdown.");
        }
        catch (AggregateException ex)
        {
            // A failed watcher must not prevent worker and lease cleanup.
            System.Diagnostics.Trace.WriteLine("Support shutdown: " + ex.GetBaseException().GetType().Name);
        }
    }
#else
    public void Dispose() => Dispose(windowsShutdown: false);
    internal void Dispose(bool windowsShutdown)
    {
        if (Interlocked.Exchange(ref disposed, 1) != 0) return;
        WanFirewall.Remove();
        power.Stop(windowsShutdown);
        unattended.Dispose();
        updates.Dispose();
    }
#endif
}
