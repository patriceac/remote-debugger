using System.Diagnostics;
using System.Security.Cryptography;
using System.Text.Json;

namespace RemoteDebugger;

internal sealed partial class UnattendedSupportHost
{
    private ServiceConsole serviceConsole = new(1, ReceiverMode.Disabled, 0, null);
    private string? consoleSid;
    private int loggedOffSession;
    private Process? signInHelper;
    private VerifiedProcessIdentity? signInIdentity, previousDesktop, directDesktop;
    private long previousEndDeadline;
    private bool ownerRelayConnected;

    private static (int Id, string? UserSid) ReadServiceConsole()
    {
        try { return InteractiveProcessLauncher.ConsoleSession(); }
        // A transitional query failure is never proof that the sign-in screen is available.
        catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or UnauthorizedAccessException) { return (0, null); }
    }

    private bool UseServiceConnection(int session, ReceiverMode mode)
    {
        if (!Enabled || profile?.Internet?.IsProtected != true) return false;
        if (workerIdentity?.SessionId == 0 || mode is ReceiverMode.LockScreen or ReceiverMode.Presence) return true;
        // A boot-bound restart or an update replacement already has a narrowly scoped receiver.
        return (workerIdentity?.SessionId != session || worker is not { HasExited: false }) && ReturningRestart() == null;
    }

    private DesktopTransport CreateServiceTransport(VerifiedProcessIdentity desktop) =>
        new("RemoteDebugger.Desktop." + Guid.NewGuid().ToString("N"), Convert.ToHexString(RandomNumberGenerator.GetBytes(32)),
            workerIdentity is { SessionId: 0 } owner ? owner.ProcessId : throw new InvalidOperationException("No connection owner."),
            desktop, ServiceOwned: true);

    private void EnsureConnection((int Id, string? UserSid) console, ReceiverMode mode)
    {
        if (worker != null && (worker.HasExited || workerIdentity?.SessionId != 0 ||
            PresenceStartupTimedOut(Volatile.Read(ref presenceStartupDeadline), Environment.TickCount64))) StopWorker();
        if (worker == null) LaunchWorker(0, ["--unattended-agent", "--console-presence"]);
        ObserveConsole(console, mode);
        SyncTray(mode == ReceiverMode.Presence ? console.Id : 0, console.UserSid ?? "");
        if (mode is not (ReceiverMode.SignedOut or ReceiverMode.LockScreen) || signInHelper != null) return;
        var helper = Process.GetProcessById(InteractiveProcessLauncher.StartUnattendedAgent(console.Id,
            ["--unattended-agent", "--service-desktop"]));
        try
        {
            var identity = ProcessIdentity.Capture(helper.Id);
            if (identity.UserSid != UnattendedSupport.SystemSid || identity.SessionId != console.Id ||
                identity.StartTicks != helper.StartTime.ToUniversalTime().Ticks ||
                !string.Equals(identity.ExecutablePath, configuration.RegisteredApplicationPath, StringComparison.OrdinalIgnoreCase))
                throw new UnauthorizedAccessException("Unexpected sign-in helper identity.");
            serviceConsole = serviceConsole with { Transport = CreateServiceTransport(identity) };
            signInHelper = helper;
            Volatile.Write(ref signInIdentity, identity);
            NotifyDesktopChange();
        }
        catch { helper.Dispose(); throw; }
    }

    // Called under sync both on the polling path and at each authenticated worker attach.
    private void ObserveConsole((int Id, string? UserSid) console, ReceiverMode mode)
    {
        int signedOut = Interlocked.Exchange(ref loggedOffSession, 0);
        var current = serviceConsole.Observe(mode, console.Id, signedOut > 0 && signedOut == console.Id || consoleSid != console.UserSid);
        if (current != serviceConsole)
        {
            DetachDesktop();
            consoleSid = console.UserSid;
            Volatile.Write(ref serviceConsole, current);
            NotifyDesktopChange();
        }
        else if (current.Transport != null && !DesktopIsAlive(current.Transport.DesktopProcess)) DetachDesktop();
    }

    private void DetachDesktop()
    {
        if (serviceConsole.Transport is { } transport)
        {
            if (serviceConsole.Mode == ReceiverMode.Registered)
            {
                previousDesktop = transport.DesktopProcess;
                previousEndDeadline = Environment.TickCount64 + 7000;
            }
            serviceConsole = serviceConsole with { Transport = null };
        }
        Volatile.Write(ref signInIdentity, null);
        if (signInHelper == null) return;
        try { if (!signInHelper.HasExited) signInHelper.Kill(); }
        catch (InvalidOperationException) { }
        finally { signInHelper.Dispose(); signInHelper = null; }
    }

    internal object DesktopStatus(VerifiedProcessIdentity caller, string pipe)
    {
        lock (sync)
        {
            var console = ReadServiceConsole();
            bool current = workerIdentity is { SessionId: 0 } owner && worker is { HasExited: false } &&
                serviceConsole is { Mode: ReceiverMode.Registered, Transport: { } transport } &&
                transport.DesktopProcess == caller && transport.Name == pipe && transport.NetworkProcessId == owner.ProcessId &&
                caller.UserSid == configuration.RegisteredUserSid && caller.SessionId == console.Id && console.UserSid == caller.UserSid &&
                Volatile.Read(ref loggedOffSession) != caller.SessionId && Enabled;
            return new { current, relayConnected = current && ownerRelayConnected };
        }
    }

    private object AttachConnection(VerifiedProcessIdentity caller, JsonElement args)
    {
        // StopWorker waits for the process while holding sync. Let it see the stop immediately.
        while (Volatile.Read(ref stopping) == 0 && Owns(caller))
        {
            if (!Monitor.TryEnter(sync, 50)) continue;
            try
            {
                if (!Owns(caller) || !Enabled) break;
                var console = ReadServiceConsole();
                var mode = ReceiverFor(console);
                var previous = serviceConsole;
                ObserveConsole(console, mode);
                if (previous != serviceConsole) RequestConsoleScan();
                if (caller.SessionId != 0)
                {
                    if (mode is not (ReceiverMode.SignedOut or ReceiverMode.LockScreen) ||
                        caller != serviceConsole.Transport?.DesktopProcess || caller.SessionId != console.Id) break;
                    return new { active = true, lockScreenOnly = mode == ReceiverMode.LockScreen,
                        desktopTransport = serviceConsole.Transport };
                }
                if (args.TryGetProperty("ready", out var ready))
                {
                    Volatile.Write(ref presenceStartupDeadline, 0);
                    idleReceiver = ready.ValueKind == JsonValueKind.True ? caller : null;
                }
                ownerRelayConnected = args.TryGetProperty("relayConnected", out var relay) && relay.ValueKind == JsonValueKind.True;
                var change = Volatile.Read(ref consoleChange);
                return new { active = true, serviceConsole, consoleChange = change?.AppliesTo(mode, console.Id, Environment.TickCount64) == true &&
                    (mode == ReceiverMode.SignedOut || InteractiveProcessLauncher.IsConsoleUnlocked(console.Id, console.UserSid!)) ? change : null };
            }
            finally { Monitor.Exit(sync); }
        }
        return new { active = false };
    }
}
