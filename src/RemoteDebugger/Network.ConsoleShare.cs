using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private volatile DesktopTransport? consentedDesktop;
    internal string? WindowsSharingScope => WindowsSharing.Scope(privateProfile, Fingerprint);

    private WindowsConsolePosition? ConsolePosition()
    {
        if (privateProfile == null || UnattendedSupport.IsLockScreenOnly) return null;
        uint session = InteractiveProcessLauncher.ActiveConsoleSessionId;
        if (session is 0 or > int.MaxValue) return null;
        if (!UnattendedSupport.IsPresence)
        {
            using var self = System.Diagnostics.Process.GetCurrentProcess();
            if (self.SessionId != session) return null;
        }
        if (UnattendedSupport.IsPresence && consentedDesktop is { } desktop &&
            desktop.DesktopProcess.SessionId != session) return null;
        long tick = Environment.TickCount64;
        return new((int)session, tick, DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() - tick,
            serviceDesktop?.SignIn ?? (UnattendedSupport.IsWorker && !UnattendedSupport.IsPresence));
    }

#if !RD_NATIVE_DESKTOP
    internal static bool IsSignInOperation(string operation, bool restarting) =>
        ConsoleShare.IsDesktopOperation(operation) || operation is "session.end" or "session.disconnect" or "revoke" or
            "session.heartbeat" or "connection.candidates" or "status" or "maintenance.status" or "ui.input.open" ||
        (restarting ? operation is "power.resume" or "power.preflight" or "power.cancelWait" : IsUpdateSessionOperation(operation));

    internal static bool AllowsPresenceRequest(string operation) => ConsoleShare.IsDesktopOperation(operation) ||
        WindowsAdmin.IsInstallationTask(operation) || operation == "maintenance.status" ||
        operation is "admin.inspect" or "admin.checkNow" or "pair.v2" or "session.heartbeat" or "session.end" or "session.disconnect" or
            "revoke" or "status" or "connection.candidates" or "ui.input.open";
#endif

    internal static bool CanUseSharedTools(ServiceConsole console, DesktopTransport? share, bool windows, bool enabled) =>
        windows && enabled && console is { Mode: ReceiverMode.Presence, SessionId: > 0 } &&
        share is { UserTools: true, ServiceOwned: false } && share.DesktopProcess.SessionId == console.SessionId &&
        share.DesktopProcess.UserSid != UnattendedSupport.SystemSid;

    // Capture the exact authorized user pipe. A later account switch must never retarget this request.
    private DesktopTransport? SharedTools(DesktopBinding? desktop, string? mobileKey)
    {
        if (desktop is not { Ready: true, State.Mode: ReceiverMode.Presence }) return null;
        var share = consentedDesktop;
        if (share == null || desktop != serviceDesktop || !desktop.Available ||
            !CanUseSharedTools(desktop.State, share, mobileKey == null, WindowsSharing.Enabled(WindowsSharingScope))) return null;
        return share;
    }

    private bool CanMaintainInstallation()
    {
        if (updateOnly || !Session.Connected || !Session.Ready || privateProfile == null || !AccessCurrent(false))
            return false;
#if RD_NATIVE_DESKTOP
        if (NativeStandby.Installed)
        {
            var share = consentedDesktop;
            if (UnattendedSupport.IsWorker && share == null) return false;
            bool admin = WindowsAdmin.ReceiverIsAdministrator();
            return NativeMaintenanceState.CanMaintain(admin, share != null && ReferenceEquals(share, consentedDesktop));
        }
#endif
        return (!UnattendedSupport.IsWorker || UnattendedSupport.IsPresence && consentedDesktop != null) &&
            WindowsAdmin.ReceiverIsAdministrator();
    }

    // Account lookup is advisory here. Never hold the desktop pipe or heartbeat open for it.
    private Task<object>? maintenanceProbe;
    private async Task<object> HeartbeatMaintenanceAsync(CancellationToken ct)
    {
        Task<object> probe;
        lock (authLock)
        {
            if (maintenanceProbe is { IsCompleted: false })
                return new MaintenanceSessionStatus(false, false, false, WindowsAdmin.Required);
            probe = maintenanceProbe = Task.Run(SessionMaintenanceStatus);
        }
        return await BoundedMaintenanceAsync(probe, ct);
    }

    internal static async Task<object> BoundedMaintenanceAsync(Task<object> probe, CancellationToken ct)
    {
        try { return await probe.WaitAsync(TimeSpan.FromMilliseconds(200), ct); }
        catch (TimeoutException) { return new MaintenanceSessionStatus(false, false, false, WindowsAdmin.Required); }
    }

    private object SessionMaintenanceStatus() => !UnattendedSupport.ScreenOnly ? Operations.Maintenance.Status :
        serviceDesktop is { Ready: true, State.Mode: ReceiverMode.Registered, Maintenance: { } status } &&
        WindowsAdmin.ReceiverIsAdministrator() ? status :
        CanMaintainInstallation()
            ? new MaintenanceSessionStatus(false, true, false, "RD verification and repair are available. Commands run as the signed-in user.")
            : new MaintenanceSessionStatus(false, false, false, WindowsAdmin.Required);

    // Called after the private ticket, controller certificate and pairing proof have been verified.
    private async Task<bool> RequestShareAsync(string? controller, string? mobileKey, CancellationToken ct, DesktopBinding? desktop)
    {
        if (!ValidPrivateIdentity(controller)) return false;
        using var wait = CancellationTokenSource.CreateLinkedTokenSource(ct, desktop?.Stop.Token ?? default);
        wait.CancelAfter(TimeSpan.FromSeconds(24));
        try
        {
            var scope = Safety.Hash($"{Fingerprint}/{controller}/{mobileKey}");
            var result = await SupportPlatform.BrokerCallAsync("console.share", new { controller = scope, windows = mobileKey == null }, wait.Token);
            var transport = result.Deserialize<DesktopTransport>(Json.Options) ?? throw new InvalidDataException();
            var control = await OpenDesktopAsync(transport, wait.Token);
            if (desktop != null) desktop.PipeAt = Environment.TickCount64;
            bool accepted = false;
            try
            {
                if (!await Wire.ReadAsync<bool>(control, wait.Token) ||
                    !InteractiveProcessLauncher.IsConsoleUnlocked(transport.DesktopProcess.SessionId, transport.DesktopProcess.UserSid))
                    return false;
                lock (authLock)
                {
                    if (serviceDesktop != desktop || wait.IsCancellationRequested ||
                        desktop != null && desktop.State.SessionId != transport.DesktopProcess.SessionId) return false;
                    accepted = true;
                    consentedDesktop = transport;
                }
                _ = WatchConsentAsync(control, desktop, transport);
                return true;
            }
            finally { if (!accepted) control.Dispose(); }
        }
        catch (Exception ex) when (!ct.IsCancellationRequested)
        {
            Status?.Invoke("Desktop share unavailable: " + ex.GetType().Name);
            return false;
        }
    }

    private async Task WatchConsentAsync(Stream control, DesktopBinding? desktop, DesktopTransport accepted)
    {
        using (control)
        using (var lifetime = CancellationTokenSource.CreateLinkedTokenSource(stop.Token, desktop?.Stop.Token ?? default))
        {
            bool ended = false;
            byte[] signal = new byte[1];
            try { ended = await control.ReadAsync(signal, lifetime.Token) == 1; }
            catch (Exception ex) when (ex is IOException or OperationCanceledException or ObjectDisposedException) { }
            if (stop.IsCancellationRequested) return;
            if (ended && signal[0] == WindowsShutdown.ShutdownSignal)
            {
                if (desktop != serviceDesktop || consentedDesktop != accepted || lifetime.IsCancellationRequested) return;
                NotifyWindowsShutdown();
                // Retire this worker only. Do not cancel a pending power operation.
                TerminationRequested?.Invoke(AgentStopReason.SupportEnded);
                return;
            }
            lock (authLock)
            {
                if (!ended && desktop != serviceDesktop) return;
                if (desktop == serviceDesktop) consentedDesktop = null;
                if (desktop != null) desktop.Ready = false;
            }
            try { await SupportPlatform.BrokerCallAsync("console.forget", new { }, stop.Token, 3); }
            catch (Exception ex) { Status?.Invoke("Could not clear approval: " + ex.GetType().Name); }
            if (ended || desktop == null) await TerminateAsync();
            else await DesktopLostAsync(desktop);
        }
    }

    // The helper receives one request per pipe, never the network grant.
    private async Task<Stream> OpenShareAsync(Request r, CancellationToken ct, DesktopTransport? pinned = null)
    {
        var target = pinned ?? consentedDesktop ?? throw new UnauthorizedAccessException("Screen sharing ended.");
        var pipe = await OpenDesktopAsync(target, ct);
        try
        {
            await Wire.WriteAsync(pipe, new Request(r.Id, "", r.Operation, r.Args, r.TimeoutSeconds, DesktopGeneration: r.DesktopGeneration), ct);
            return pipe;
        }
        catch { pipe.Dispose(); throw; }
    }

    private async Task<Reply> CallSharedDesktopAsync(Request r, CancellationToken ct)
    {
        await using var pipe = await OpenShareAsync(r, ct);
        return await Wire.ReadAsync<Reply>(pipe, ct);
    }

    private async Task StreamSharedDesktopAsync(Stream network, Request r, CancellationToken ct)
    {
        await using var pipe = await OpenShareAsync(r, ct);
        await RelayDesktopAsync(network, pipe, ct);
    }
}
