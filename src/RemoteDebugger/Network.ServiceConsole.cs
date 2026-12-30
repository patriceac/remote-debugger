using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    // One network owner for the life of the service worker. Only the local
    // desktop pipes are disposable when Windows replaces the active console.
    private sealed class DesktopBinding(ServiceConsole state, DesktopBinding? previous)
    {
        internal readonly ServiceConsole State = state;
        // The helper pipe can arrive after the initial observation of this generation.
        internal readonly long ObservedAt = previous != null && previous.State.Generation == state.Generation
            ? previous.ObservedAt : Environment.TickCount64;
        internal long RequestAt, PipeAt, ReadyAt;
        internal DesktopSetupTiming? Setup => RequestAt == 0 || PipeAt == 0 ? null :
            new(RequestAt - ObservedAt, PipeAt - RequestAt, ReadyAt - PipeAt);
        internal readonly CancellationTokenSource Stop = new();
        // Interrupt only a pending local read when a better source becomes available.
        internal readonly CancellationTokenSource CaptureChanged = new();
        internal volatile bool Ready;
        internal volatile MaintenanceSessionStatus? Maintenance;
        internal string? Failure;
        internal bool Started; // guarded by authLock
        internal bool SignIn => State.Mode is ReceiverMode.SignedOut or ReceiverMode.LockScreen;
        internal bool CurrentConsole => !Stop.IsCancellationRequested && State.SessionId > 0 &&
            InteractiveProcessLauncher.ActiveConsoleSessionId == State.SessionId;
        internal bool Available => CurrentConsole &&
            (State.Mode == ReceiverMode.Presence || State.Transport is { ServiceOwned: true } pipe &&
                pipe.DesktopProcess.SessionId == State.SessionId && pipe.NetworkProcessId == Environment.ProcessId);
    }

    private volatile DesktopBinding? serviceDesktop;

    // Called only by PairingTransport after controller proof. A successful launch is
    // not a grant. Wait for the broker to verify the app on this exact login.
    private async Task<DesktopBinding?> PrepareRegisteredDesktopAsync(ServiceConsole original, CancellationToken ct)
    {
        var result = await SupportPlatform.BrokerCallAsync("unattended.attach", new { prepareRegistered = original.Generation }, ct, 8);
        if (!result.TryGetProperty("preparing", out var preparing) || !preparing.GetBoolean()) return null;
        long deadline = Environment.TickCount64 + 8000;
        while (serviceDesktop is { CurrentConsole: true } current &&
            current.State.IsRegisteredLogin(original.Generation, original.SessionId))
        {
            if (current.Available) return current;
            if (Environment.TickCount64 >= deadline) break;
            await Task.Delay(50, ct);
        }
        return null;
    }

    private readonly SemaphoreSlim captureReady = new(0, 1);
    private void MarkReady(DesktopBinding desktop)
    {
        desktop.ReadyAt = Environment.TickCount64;
        desktop.Ready = true;
        desktop.CaptureChanged.Cancel();
        try { captureReady.Release(); }
        catch (SemaphoreFullException) { } // One wake is enough to recheck the current source.
    }
    internal bool AwaitingDesktop => serviceDesktop is not { Ready: true };
    private long initialDesktop;
    internal bool IsServiceDesktop => desktopTransport is { ServiceOwned: true, PendingRestartBinding: null };
    internal bool RelayConnected => IsServiceDesktop ? serviceRelay : Internet?.Connected == true;
    private bool serviceRelay;

    internal async Task<bool> ServiceDesktopCurrentAsync()
    {
        var state = await SupportPlatform.BrokerCallAsync("unattended.desktopStatus", new { pipe = desktopTransport!.Name }, stop.Token, 3);
        serviceRelay = state.GetProperty("relayConnected").GetBoolean();
        return state.GetProperty("current").GetBoolean();
    }

    internal void ObserveServiceConsole(ServiceConsole state)
    {
        if (!UnattendedSupport.IsPresence || state.Generation <= 0 || privateProfile == null)
            throw new UnauthorizedAccessException("Unexpected network owner.");
        DesktopBinding? old;
        DesktopBinding next;
        lock (authLock)
        {
            old = serviceDesktop;
            if (old?.State.Generation > state.Generation) return;
            if (old != null && old.State == state)
            {
                // WTS or the private access lease may not have been ready on the first observation.
                if (!old.Started && Paired && controllerMobileKey == null) StartServiceDesktop(old);
                return;
            }
            serviceDesktop = next = new(state, old);
            consentedDesktop = null;
            // A login can be observed before the registered app claims its first pipe.
            // Check for a prior loss before retiring the old snapshot ourselves.
            if (Paired && old != null && RejectRegisteredRebind(old.State, old.Stop.IsCancellationRequested, state))
                _ = DesktopLostAsync(next);
        }
        old?.Stop.Cancel();
        old?.CaptureChanged.Cancel();
        if (!Paired) return;
        // A phone's consent never follows a Windows session change.
        if (controllerMobileKey != null) { _ = TerminateAsync(); return; }
        StartServiceDesktop(next);
    }

    internal static bool RejectRegisteredRebind(ServiceConsole previous, bool lost, ServiceConsole next) =>
#if RD_NATIVE_DESKTOP
        NativeVideoHandoff.RejectRebind(previous, lost, next);
#else
        next.Mode == ReceiverMode.Registered && previous.Generation == next.Generation &&
        (previous.Transport != null || lost);
#endif

    private void StartServiceDesktop(DesktopBinding desktop)
    {
        CancellationToken grant;
        DesktopHandoff handoff;
        lock (authLock)
        {
            if (desktop.Started || serviceDesktop != desktop || !desktop.Available ||
                !Session.Connected || !AccessCurrent(controllerMobileKey != null) || updateOnly) return;
            desktop.Started = true;
            if (desktop.State.Mode == ReceiverMode.Presence && consentedDesktop != null) { MarkReady(desktop); return; }
            grant = grantLifetime.Token;
            handoff = new(Fingerprint, tokenHash, controllerBinaryHash, ExecutableIdentity.Sha256, DateTimeOffset.UtcNow.AddSeconds(35),
                false, StartedUtc: Session.StartedUtc, ControllerFingerprint: controllerFingerprint, MobileKey: controllerMobileKey,
                DesktopGeneration: desktop.State.Generation, LockScreenOnly: desktop.State.Mode == ReceiverMode.LockScreen);
        }
        _ = AttachServiceDesktopAsync(desktop, grant, handoff);
    }

    private async Task AttachServiceDesktopAsync(DesktopBinding desktop, CancellationToken grant, DesktopHandoff handoff)
    {
        using var lifetime = CancellationTokenSource.CreateLinkedTokenSource(stop.Token, grant, desktop.Stop.Token);
        var ct = lifetime.Token;
        try
        {
            if (desktop.State.Mode == ReceiverMode.Presence)
            {
                // Logon can be reported while Windows is still bringing up the user desktop.
                lifetime.CancelAfter(TimeSpan.FromSeconds(15));
                while (InteractiveProcessLauncher.SessionLocked(desktop.State.SessionId) != false)
                    await Task.Delay(25, ct);
                lifetime.CancelAfter(Timeout.InfiniteTimeSpan);
                desktop.RequestAt = Environment.TickCount64;
                if (await RequestShareAsync(handoff.ControllerFingerprint, handoff.MobileKey, ct, desktop))
                { MarkReady(desktop); return; }
                if (!ct.IsCancellationRequested) await TerminateAsync();
                return;
            }
            lifetime.CancelAfter(TimeSpan.FromSeconds(desktop.State.Mode == ReceiverMode.Registered ? 30 : 15));
            desktop.RequestAt = Environment.TickCount64;
            await using var control = await OpenDesktopAsync(desktop.State.Transport!, ct);
            desktop.PipeAt = Environment.TickCount64;
            await Wire.WriteAsync(control, true, ct);
            await Wire.WriteAsync(control, handoff, ct);
            if (!await Wire.ReadAsync<bool>(control, ct)) throw new UnauthorizedAccessException();
            MarkReady(desktop);
            while (!ct.IsCancellationRequested)
            {
                lifetime.CancelAfter(TimeSpan.FromSeconds(5));
                await Wire.WriteAsync(control, Session.Connected, ct);
                desktop.Maintenance = await Wire.ReadAsync<MaintenanceSessionStatus>(control, ct);
                await Task.Delay(1000, ct);
            }
        }
        catch (Exception ex) when (ex is IOException or OperationCanceledException or UnauthorizedAccessException or
            InvalidOperationException or System.ComponentModel.Win32Exception or System.Text.Json.JsonException)
        {
            if (!desktop.Stop.IsCancellationRequested && !stop.IsCancellationRequested && !grant.IsCancellationRequested)
            {
                desktop.Failure = (desktop.PipeAt == 0 ? "pipe" : desktop.ReadyAt == 0 ? "grant" : "keepalive")
                    + ":" + ex.GetType().Name;
                await DesktopLostAsync(desktop);
            }
        }
    }

    private async Task DesktopLostAsync(DesktopBinding lost)
    {
        lost.Ready = false;
        lost.Stop.Cancel();
        // Windows sometimes tears down the old app before reporting logoff.
        // Fail closed immediately. Only a different broker-confirmed console may resume.
        try { await Task.Delay(30000, stop.Token); }
        catch (OperationCanceledException) { return; }
        // A replacement sign-in helper may belong to the same console generation.
        Task end;
        lock (authLock) end = serviceDesktop == lost && Paired ? TerminateAsync() : Task.CompletedTask;
        await end;
    }

#if !RD_NATIVE_DESKTOP
    internal static bool OwnerOperation(string operation) => operation is
        "session.heartbeat" or "session.disconnect" or "session.end" or "revoke" or "connection.candidates";

    internal static bool DesktopRequestAllowed(ReceiverMode mode, string operation) => mode switch
    {
        ReceiverMode.Registered => !OwnerOperation(operation) && operation != "pair.v2" && !UpdateAdminProof.IsAdminRequest(operation),
        ReceiverMode.LockScreen or ReceiverMode.SignedOut => ConsoleShare.IsDesktopOperation(operation) ||
            operation is "ui.input.open" or "status" or "maintenance.status",
        ReceiverMode.Presence => AllowsPresenceRequest(operation),
        _ => false
    };
#endif

    internal static bool MatchesDesktop(long request, long current, long initial) =>
#if RD_NATIVE_DESKTOP
        NativeVideoHandoff.Desktop(request, current, initial);
#else
        current > 0 && (request == current || request == 0 && current == initial);
#endif

    private async Task<bool> LockServiceDesktopAsync(Request request, DesktopBinding desktop, CancellationToken grant, CancellationToken ct)
    {
        if (!desktop.Available || desktop.State.Mode != ReceiverMode.Registered ||
            !MatchesDesktop(request.DesktopGeneration, desktop.State.Generation, initialDesktop)) return false;
        using var life = CancellationTokenSource.CreateLinkedTokenSource(ct, grant, desktop.Stop.Token);
        await using var pipe = await OpenDesktopAsync(desktop.State.Transport!, life.Token);
        await Wire.WriteAsync(pipe, false, life.Token);
        await Wire.WriteAsync(pipe, request with { Operation = "screen.lock", KeepAlive = false }, life.Token);
        return (await Wire.ReadAsync<Reply>(pipe, life.Token)).Ok;
    }

    private static async Task ForwardServiceDesktopAsync(Stream network, Request request, DesktopBinding desktop,
        CancellationToken grant, CancellationToken ct)
    {
        using var life = CancellationTokenSource.CreateLinkedTokenSource(ct, grant, desktop.Stop.Token);
        await using var pipe = await OpenDesktopAsync(desktop.State.Transport!, life.Token);
        await Wire.WriteAsync(pipe, false, life.Token);
        await Wire.WriteAsync(pipe, request, life.Token);
        await RelayDesktopAsync(network, pipe, life.Token);
    }
}
