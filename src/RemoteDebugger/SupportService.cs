using System.IO.Pipes;
using System.ServiceProcess;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class SupportService
{
    public static int Run()
    {
        if (Environment.UserInteractive) return 3;
        ServiceBase.Run(new WindowsSupportService());
        return 0;
    }

    private sealed class WindowsSupportService : ServiceBase
    {
        private CancellationTokenSource? lifetime;
        private SupportBrokerHost? host;

        public WindowsSupportService()
        {
            ServiceName = SupportPlatformPaths.ServiceName;
            CanStop = true;
            CanShutdown = true;
            CanHandleSessionChangeEvent = true;
            AutoLog = true;
        }

        protected override void OnStart(string[] args)
        {
            lifetime = new CancellationTokenSource();
            host = new SupportBrokerHost(lifetime.Token);
            host.Start();
            if (NativeStandby.Installed) _ = host.ReturnToStandbyAsync(Stop);
        }

        protected override void OnStop() => StopHost();
        protected override void OnShutdown() => StopHost(windowsShutdown: true);
        protected override void OnSessionChange(SessionChangeDescription change) => host?.SessionChanged(change);

        private void StopHost(bool windowsShutdown = false)
        {
            if (windowsShutdown) host?.NotifySystemShutdown();
            lifetime?.Cancel();
            host?.Dispose(windowsShutdown);
            lifetime?.Dispose();
            host = null;
            lifetime = null;
        }
    }
}

internal sealed class SupportBrokerHost : IDisposable
{
    private readonly CancellationToken lifetime;
    private readonly SupportConfiguration configuration;
    private readonly PrivilegedUpdateManager updates;
    private readonly PrivilegedPowerManager power;
    private readonly UnattendedSupportHost unattended;
    private readonly ConsoleShareBroker shares = new();
    private readonly SemaphoreSlim clients = new(16, 16);
    private int sessionGeneration;
    private Task? server;
    private int disposed;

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

    public void Start()
    {
        WanFirewall.Remove(); // Prune a lease left by a previous service crash.
        power.Start();
        server = Task.Run(AcceptAsync);
        unattended.Start();
        if (NativeStandby.Installed) _ = Task.Run(() => NativeStandby.ListenAsync(unattended, lifetime), lifetime);
        _ = Task.Run(AfterServiceStartAsync, lifetime);
    }

    // Let SCM unload this session-only process once the Rust receiver is
    // healthy. Recheck work immediately before stopping, including reconnects.
    internal async Task ReturnToStandbyAsync(Action stop)
    {
        while (!lifetime.IsCancellationRequested)
        {
            await Task.Delay(TimeSpan.FromSeconds(2), lifetime).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            if (lifetime.IsCancellationRequested) return;
            if (updates.HasActiveWork || power.RestartPending ||
                File.Exists(Path.Combine(SupportPlatformPaths.StateDirectory, "power-operation.json")) ||
                UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending) || SoftwareDelivery.Active || NativeStandby.Busy)
            {
                unattended.KeepActive();
                continue;
            }
            if (unattended.TryPark()) { stop(); return; }
        }
    }

    private async Task AfterServiceStartAsync()
    {
        // Both the installer and the feed start this service before committing the new files.
        while (UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending)) await Task.Delay(1000, lifetime);
        if (lifetime.IsCancellationRequested) return;
        try { SupportInstaller.EnsureInteractiveQueryAccess(); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Service query access deferred: " + ex.GetType().Name); }
        // A feed swap can replace the app's explicit ACL. Fix it before any user's shortcut needs it.
        try { using var image = ConsoleShareBroker.OpenInteractiveApplication(configuration.PublisherThumbprint); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Application launch access deferred: " + ex.GetType().Name); }
        RuntimeCache.AfterCommit();
        try { SupportInstaller.MigrateUpdater(configuration, lifetime); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Updater migration deferred: " + ex.GetType().Name); }
        _ = Task.Run(() => SoftwareDelivery.ListenAsync(configuration, lifetime), lifetime);
        await UpdaterEnrollment.StartMachineAsync(configuration, MachineEnrollmentIdentity, lifetime);
        if (UpdaterEnrollment.Ready && File.Exists(WindowsFeed.Enrolled)) await MachineUpdateCheck.ListenAsync(lifetime);
    }

    private string? MachineEnrollmentIdentity() => UpdaterEnrollment.EligibleIdentity(UnattendedSupport.Root, unattended.Enabled);

    internal void SessionChanged(SessionChangeDescription change)
    {
        Interlocked.Increment(ref sessionGeneration);
        unattended.NoteSessionChange(change);
        shares.Reset();
        power.SessionChanged(change);
    }

    internal bool NotifySystemShutdown(VerifiedProcessIdentity? desktop = null) =>
        !power.RestartPending && unattended.NotifyShutdown(desktop);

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
                    if (!Guid.TryParse(request.Id, out _)) throw new ArgumentException("Broker request id must be a UUID.");
                    if (caller.SessionId == 0 && !WindowsAdmin.IsInstallationTask(request.Operation) &&
                        request.Operation is not ("unattended.attach" or "update.status" or "updater.checkNow" or "console.share" or "console.forget"))
                        throw new UnauthorizedAccessException("Machine presence cannot perform privileged operations.");
                    if (unattended.IsLockScreenWorker(caller) && request.Operation != "unattended.attach" &&
                        (!unattended.IsCurrentSignInHelper(caller) || request.Operation is not
                        ("update.status" or "updater.checkNow" or "unattended.secureAttention")))
                        throw new UnauthorizedAccessException("This connection is limited to Windows sign-in.");
                    if (request.Operation == "firewall.wan.open")
                    {
                        if (unattended.Owns(caller)) throw new UnauthorizedAccessException("Automatic WAN requires an interactive agent.");
                        await WanFirewall.ServeAsync(pipe, request, configuration.RegisteredApplicationPath, lifetime);
                        return;
                    }
                    if (request.Operation == "maintenance.open")
                    {
                        var lease = caller.CreateLease();
                        lease.Validate();
                        await Wire.WriteAsync(pipe, Reply.Success(request.Id, new { active = true, leaseId = lease.LeaseId, processId = lease.ProcessId, sessionId = lease.SessionId, protocolVersion = SupportPlatformPaths.ProtocolVersion, interactiveInput = false }), requestTimeout.Token);
                        await ServeMaintenanceAsync(pipe, lease, lifetime);
                        return;
                    }

                    requestTimeout.CancelAfter(request.Operation switch
                    {
                        "update.stage" => TimeSpan.FromSeconds(SupportOperationTimeouts.UpdateStageSeconds),
                        "update.arm" => TimeSpan.FromMinutes(1),
                        "platform.status" => TimeSpan.FromSeconds(SupportOperationTimeouts.PlatformStatusExecutionSeconds),
                        "firewall.ensure" => TimeSpan.FromSeconds(SupportOperationTimeouts.FirewallEnsureExecutionSeconds),
                        _ => TimeSpan.FromSeconds(35)
                    });

                    object result = request.Operation switch
                    {
                        "unattended.configure" => unattended.Configure(caller, request.Args),
                        "unattended.claim" => unattended.Claim(caller),
                        "unattended.desktopStatus" => unattended.DesktopStatus(caller, request.Args.Str("pipe")),
                        "unattended.releaseDesktop" => unattended.ReleaseDesktop(caller,
                            request.Args.TryGetProperty("end", out var end) && end.ValueKind == JsonValueKind.True),
                        "unattended.attach" => await unattended.AttachAsync(caller, request.Args, requestTimeout.Token),
                        "unattended.shutdown" when caller.SessionId > 0 && !unattended.Owns(caller) =>
                            NotifySystemShutdown(caller),
                        "console.share" when caller.SessionId == 0 && unattended.Enabled && unattended.Owns(caller) =>
                            await shares.PrepareAsync(caller, configuration, request.Args.Str("controller"),
                                request.Args.TryGetProperty("windows", out var windows) && windows.ValueKind == JsonValueKind.True
                                    ? unattended.SharingScope : null, requestTimeout.Token),
                        "console.forget" when caller.SessionId == 0 && unattended.Owns(caller) => shares.Reset(),
                        var op when WindowsAdmin.IsInstallationTask(op) => await MaintainInstallationAsync(caller, request, requestTimeout.Token),
                        "unattended.secureAttention" when unattended.Owns(caller) => SendSecureAttention(pipe),
                        "platform.status" => await GetStatusAsync(caller, requestTimeout.Token),
                        "updater.prepare" when !unattended.Owns(caller) => MachineEnrollmentIdentity() != null
                            ? new { machineManaged = true } : SupportInstaller.PrepareUpdater(configuration, null),
                        "updater.enrolled" when !unattended.Owns(caller) => SupportInstaller.PrepareUpdater(configuration, request.Args.Str("updater")),
                        "updater.checkNow" when caller.SessionId != 0 || unattended.Enabled && unattended.Owns(caller) => SupportInstaller.CheckForUpdatesNow(),
                        "firewall.ensure" => await FirewallManager.EnsureAsync(configuration.RegisteredApplicationPath, requestTimeout.Token),
                        "update.stage" => await updates.StageAsync(caller, request.Args, requestTimeout.Token),
                        "update.arm" => await updates.ArmAsync(caller, request.Args, requestTimeout.Token),
                        "update.startupHealthy" => await updates.ReportStartupHealthyAsync(caller, request.Args, requestTimeout.Token),
                        "update.probe" => await updates.ReportRemoteHealthyAsync(caller, request.Args, requestTimeout.Token, commit: false),
                        "update.remoteHealthy" => await CommitAsync(caller, request.Args, requestTimeout.Token),
                        "update.status" => updates.Status(request.Args),
                        "update.cancel" => await updates.CancelAsync(request.Args, requestTimeout.Token),
                        "power.abandonRestart" when unattended.Owns(caller) => power.Dispatch(caller, request.Operation, request.Args),
                        "power.preflight" or "power.validateLogin" or "power.issue" or "power.cancel" or "power.returned" => power.Dispatch(caller, request.Operation, request.Args),
                        _ => throw new ArgumentException("Unsupported privileged broker operation.")
                    };
                    bool keepAlive = request.KeepAlive && request.Operation != "update.arm";
                    await Wire.WriteAsync(pipe, Reply.Success(request.Id, result) with { KeepAlive = keepAlive }, requestTimeout.Token);
                    if (!keepAlive) return;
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

    private async Task ServeMaintenanceAsync(NamedPipeServerStream pipe, MaintenanceLease lease, CancellationToken lifetime)
    {
        while (!lifetime.IsCancellationRequested && pipe.IsConnected)
        {
            Request request;
            try { request = await Wire.ReadAsync<Request>(pipe, lifetime); }
            catch (Exception ex) when (ex is IOException or OperationCanceledException or ObjectDisposedException) { return; }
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
                await Wire.WriteAsync(pipe, Reply.Failure(request.Id, "maintenance_invalid_request", ex.Message), lifetime);
                continue;
            }

            // A lease can outlive a lock or fast user switch. Check the actual console
            // token for every command, including requests from older desktop clients.
            int generation = Volatile.Read(ref sessionGeneration);
            bool Allowed() => WindowsAdmin.IsActiveAdministrator(lease.SessionId, lease.UserSid) &&
                generation == Volatile.Read(ref sessionGeneration);
            if (!Allowed())
            {
                await Wire.WriteAsync(pipe, Reply.Failure(request.Id, "administrator_required", WindowsAdmin.Required), lifetime);
                continue;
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
                return;
            }
            disconnectWatch.Cancel();
            try { await disconnected; } catch (OperationCanceledException) { }
            Reply reply;
            try { reply = Reply.Success(request.Id, await running); }
            catch (OperationCanceledException) { reply = Reply.Failure(request.Id, "maintenance_cancelled", "Privileged command was cancelled or reached its deadline."); }
            catch (Exception ex) { reply = Reply.Failure(request.Id, "maintenance_failed", ex.Message); }
            try { await Wire.WriteAsync(pipe, reply, lifetime); }
            catch (Exception ex) when (ex is IOException or OperationCanceledException or ObjectDisposedException) { return; }
        }
    }

    public void Dispose() => Dispose(windowsShutdown: false);
    internal void Dispose(bool windowsShutdown)
    {
        if (Interlocked.Exchange(ref disposed, 1) != 0) return;
        WanFirewall.Remove();
        power.Stop(windowsShutdown);
        unattended.Dispose();
        updates.Dispose();
        // Active pipe handlers still release their slots while service cancellation
        // unwinds. The managed semaphore is collected after those handlers finish.
    }
}
