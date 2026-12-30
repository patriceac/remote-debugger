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
    private DesktopTransport? signInTransport;
    private string videoSource = "not_started";
    private string? videoScope;
#if RD_NATIVE_DESKTOP
    private NativeConsole.Lease video;
    private int videoSession => video.Session;
    private long videoDeadline => video.Deadline;
#else
    private int videoSession;
    private long videoDeadline;
    private VideoWarmup? warmup;
#endif
    private (long Generation, int Session, string Sid)? prepared;
    private VerifiedProcessIdentity? signInIdentity, previousDesktop, directDesktop;
    private long previousEndDeadline;
    private bool ownerRelayConnected;

#if RD_NATIVE_DESKTOP
    private NativeConsole.Launch NextHelper(ReceiverMode mode, int session)
    {
        var change = Volatile.Read(ref consoleChange);
        return NativeConsole.Helper(video, mode, session, signInHelper != null ? 1 : 0, Environment.TickCount64,
            change is { SignedOut: true } && change.SessionId == session ? change.At : 0);
    }
#else
    internal static bool VideoLeaseCurrent(int session, int active, long deadline, long now) =>
        session > 0 && session == active && now < deadline;

    // One cold start and at most one observed exit per lease. A failed
    // launch consumes its attempt before starting the process.
    internal sealed class VideoWarmup(bool cold)
    {
        private bool pending = cold, replaced, closing;
        internal bool Retiring(int session, WindowsConsoleChange? change, long now) =>
            closing && change is { SignedOut: true } && change.SessionId == session && now - change.At is >= 0 and < 1000;
        private long retryAt;
        internal bool Needed(ReceiverMode mode, bool running, long now) =>
            pending && !running && now >= retryAt && mode is ReceiverMode.Presence or ReceiverMode.Registered;
        internal void Consume() => pending = false;
        internal void Exited(long now, int exitCode)
        {
            // An explicit termination can arrive while WTS still names the outgoing user.
            // Don't start another process in that session while Windows is closing it.
            if (exitCode == 0x40010004 /* DBG_TERMINATE_PROCESS */) closing = true;
            if (replaced || closing) return;
            retryAt = now + 100;
            replaced = pending = true;
        }
    }
#endif

    private void ClearVideoLease()
    {
#if RD_NATIVE_DESKTOP
        video = default;
#else
        videoSession = 0;
        warmup = null;
#endif
        CancelPreparation();
    }

    private void CancelPreparation()
    {
        if (prepared == null) return;
        prepared = null;
        shares.PrepareForUnlock(0, null, configuration.PublisherThumbprint, lifetime);
    }

#if !RD_NATIVE_DESKTOP
    // Only the authenticated session-zero owner renews this lease. Keeping the process
    // warm never makes it the active user desktop or carries a grant to another login.
    private bool RefreshVideoLease((int Id, string? UserSid) console, ReceiverMode mode, bool? watching)
    {
        long now = Environment.TickCount64;
        if (videoSession != 0 && !VideoLeaseCurrent(videoSession, console.Id, videoDeadline, now))
        {
            ClearVideoLease();
            if (serviceConsole.Mode is not (ReceiverMode.SignedOut or ReceiverMode.LockScreen)) StopSignInHelper();
        }
        if (watching == false || mode == ReceiverMode.Disabled || console.Id <= 0 ||
            workerIdentity?.SessionId != 0 || worker is not { HasExited: false } ||
            (watching != true && videoSession == 0) || !WindowsSharing.Enabled(videoScope ??= SharingScope))
        {
            ClearVideoLease();
            return false;
        }
        if (watching == true)
        {
            warmup ??= new(signInHelper == null && mode is (ReceiverMode.Presence or ReceiverMode.Registered));
            videoSession = console.Id;
            videoDeadline = now + 5000;
        }
        if (prepared is { } pending && (pending.Session != console.Id || pending.Sid != console.UserSid ||
            mode is not (ReceiverMode.LockScreen or ReceiverMode.Presence))) CancelPreparation();
        return true;
    }
#endif

    private static (int Id, string? UserSid) ReadServiceConsole()
    {
        try { return InteractiveProcessLauncher.ConsoleSession(); }
        // A transitional query failure is never proof that the sign-in screen is available.
        catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or UnauthorizedAccessException) { return (0, null); }
    }

    private bool UseServiceConnection(int session, ReceiverMode mode)
    {
        if (!Enabled || profile?.Internet?.IsProtected != true) return false;
#if RD_NATIVE_DESKTOP
        return NativeConsole.Connection(mode, session, workerIdentity?.SessionId ?? -1, worker is { HasExited: false } ? 1 : 0) switch
        {
            1 => true,
            2 => ReturningRestart() == null,
            _ => false
        };
#else
        if (workerIdentity?.SessionId == 0 || mode is ReceiverMode.LockScreen or ReceiverMode.Presence) return true;
        // A boot-bound restart or an update replacement already has a narrowly scoped receiver.
        return (workerIdentity?.SessionId != session || worker is not { HasExited: false }) && ReturningRestart() == null;
#endif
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
        bool leased = ObserveConsole(console, mode);
        if (!NativeStandby.Installed) SyncTray(mode == ReceiverMode.Presence ? console.Id : 0, console.UserSid ?? "");
#if RD_NATIVE_DESKTOP
        var launch = NextHelper(mode, console.Id);
        bool signIn = launch == NativeConsole.Launch.SignIn;
        if (!signIn && (launch != NativeConsole.Launch.Warmup || !leased ||
            InteractiveProcessLauncher.ActiveConsoleSessionId != console.Id || InteractiveProcessLauncher.SessionLocked(console.Id) != false ||
            !WindowsSharing.Enabled(videoScope))) return;
        video.Pending = 0;
#else
        bool signIn = NeedsSignInHelper(mode, signInHelper != null);
        // WTS can still report the outgoing session as signed out until the new console attaches.
        if (mode == ReceiverMode.SignedOut && warmup?.Retiring(console.Id, Volatile.Read(ref consoleChange), Environment.TickCount64) == true) return;
        if (!signIn && (!leased || warmup?.Needed(mode, signInHelper != null, Environment.TickCount64) != true ||
            !VideoLeaseCurrent(videoSession, console.Id, videoDeadline, Environment.TickCount64) ||
            InteractiveProcessLauncher.ActiveConsoleSessionId != console.Id || InteractiveProcessLauncher.SessionLocked(console.Id) != false ||
            !WindowsSharing.Enabled(videoScope))) return;
        warmup?.Consume();
#endif
        Process helper;
        try
        {
            helper = Process.GetProcessById(InteractiveProcessLauncher.StartUnattendedAgent(console.Id,
                ["--unattended-agent", "--service-desktop"]));
        }
        catch (System.ComponentModel.Win32Exception ex)
        {
            videoSource = "launch_failed_" + ex.NativeErrorCode;
            throw;
        }
        try
        {
            var identity = ProcessIdentity.Capture(helper.Id);
            if (identity.UserSid != UnattendedSupport.SystemSid || identity.SessionId != console.Id ||
                identity.StartTicks != helper.StartTime.ToUniversalTime().Ticks ||
                !string.Equals(identity.ExecutablePath, configuration.RegisteredApplicationPath, StringComparison.OrdinalIgnoreCase))
                throw new UnauthorizedAccessException("Unexpected sign-in helper identity.");
            // Retain a handle so Windows can report the exit code after logoff.
            try
            {
                _ = helper.Handle;
                helper.Exited += (_, _) => { RequestConsoleScan(); NotifyDesktopChange(); };
                helper.EnableRaisingEvents = true;
            }
            catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or InvalidOperationException) { }
            signInTransport = CreateServiceTransport(identity);
            videoSource = "attached";
            if (signIn) serviceConsole = serviceConsole with { Transport = signInTransport };
            signInHelper = helper;
            Volatile.Write(ref signInIdentity, identity);
            NotifyDesktopChange();
        }
        catch { helper.Dispose(); throw; }
    }

    // Called under sync both on the polling path and at each authenticated worker attach.
    private bool ObserveConsole((int Id, string? UserSid) console, ReceiverMode mode, bool? watching = null)
    {
        int signedOut = Interlocked.Exchange(ref loggedOffSession, 0);
#if RD_NATIVE_DESKTOP
        // Only the authenticated session-zero owner can renew. The helper is
        // never a source of permission, even when reused for the next desktop.
        bool sharing = watching != false && (watching == true || videoSession != 0) &&
            workerIdentity?.SessionId == 0 && worker is { HasExited: false } && WindowsSharing.Enabled(videoScope ??= SharingScope);
        bool matches = sharing && signInTransport is { } saved && saved.NetworkProcessId == workerIdentity?.ProcessId &&
            saved.DesktopProcess.SessionId == console.Id && signInHelper is { HasExited: false };
        var next = video;
        var actions = NativeConsole.Observe(ref next, new NativeConsole.Observation
        {
            Now = Environment.TickCount64, PreviousMode = serviceConsole.Mode, PreviousSession = serviceConsole.SessionId,
            Mode = mode, Session = console.Id, LoggedOff = signedOut, SameUser = consoleSid == console.UserSid ? 1 : 0,
            Watch = watching switch { true => 1, false => 0, _ => -1 }, Sharing = sharing ? 1 : 0,
            Helper = signInHelper != null ? 1 : 0, HelperMatches = matches ? 1 : 0,
            PreparedMatches = prepared is { } p && p.Session == console.Id && p.Sid == console.UserSid ? 1 : 0,
            PreparedGeneration = prepared?.Generation == serviceConsole.Generation ? 1 : 0,
            UserPresent = !string.IsNullOrEmpty(console.UserSid) ? 1 : 0
        });
        if (actions.HasFlag(NativeConsole.Change.CancelPreparation)) CancelPreparation();
        if (actions.HasFlag(NativeConsole.Change.Retire))
        {
            video = default;
            StopSignInHelper();
        }
        video = next;
        bool leased = videoSession != 0;
        bool signIn = actions.HasFlag(NativeConsole.Change.SignIn);
        bool reuse = actions.HasFlag(NativeConsole.Change.Reuse);
        var current = actions.HasFlag(NativeConsole.Change.Changed)
            ? new ServiceConsole(serviceConsole.Generation + 1, mode, console.Id, null) : serviceConsole;
        if (actions.HasFlag(NativeConsole.Change.KeepRegistered)) current = current.WithRegisteredPipe(serviceConsole.RegisteredPipe);
#else
        if (signedOut > 0) CancelPreparation();
        bool leased = RefreshVideoLease(console, mode, watching);
        bool signIn = mode is ReceiverMode.SignedOut or ReceiverMode.LockScreen;
        bool reuse = leased && signInTransport is { } saved && saved.NetworkProcessId == workerIdentity?.ProcessId &&
            saved.DesktopProcess.SessionId == console.Id && signInHelper is { HasExited: false };
        var current = serviceConsole.Observe(mode, console.Id, signedOut > 0 && signedOut == console.Id || consoleSid != console.UserSid);
#endif
        if (current != serviceConsole)
        {
            DetachDesktop(keepSignIn: reuse);
            if (current.RegisteredPipe is { } listener && (listener.NetworkProcessId != workerIdentity?.ProcessId ||
                listener.DesktopProcess.UserSid != console.UserSid || !DesktopIsAlive(listener.DesktopProcess)))
                current = current.WithRegisteredPipe(null);
            if (signIn && reuse) current = current with { Transport = signInTransport };
            consoleSid = console.UserSid;
            Volatile.Write(ref serviceConsole, current);
            NotifyDesktopChange();
        }
        else if (current.Transport != null && !DesktopIsAlive(current.Transport.DesktopProcess)) DetachDesktop();
        if (!signIn && !reuse && signInHelper != null) StopSignInHelper();
#if RD_NATIVE_DESKTOP
        if (actions.HasFlag(NativeConsole.Change.Prepare) && console.UserSid is { Length: > 0 } sid)
#else
        if (leased && mode == ReceiverMode.LockScreen && console.UserSid is { Length: > 0 } sid &&
            prepared?.Generation != current.Generation && signedOut == 0)
#endif
        {
            prepared = (current.Generation, console.Id, sid);
            shares.PrepareForUnlock(console.Id, sid, configuration.PublisherThumbprint, lifetime);
        }
        return leased;
    }

    private void DetachDesktop(bool keepSignIn = false)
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
        if (!keepSignIn) StopSignInHelper();
    }

    private void StopSignInHelper()
    {
        bool leasedConsole = signInTransport?.DesktopProcess.SessionId == videoSession && videoSession > 0;
        signInTransport = null;
        Volatile.Write(ref signInIdentity, null);
        if (signInHelper == null) return;
        try
        {
            if (signInHelper.HasExited)
            {
                videoSource = "worker_exited";
                try
                {
                    int code = signInHelper.ExitCode;
                    videoSource += "_" + code;
#if RD_NATIVE_DESKTOP
                    if (leasedConsole) NativeConsole.Exited(ref video, Environment.TickCount64, code);
#else
                    if (leasedConsole) warmup?.Exited(Environment.TickCount64, code);
#endif
                }
                catch (System.ComponentModel.Win32Exception) { }
            }
            else
            {
                videoSource = videoSession == 0 ? "lease_ended" : "source_retired";
                signInHelper.Kill();
            }
        }
        catch (InvalidOperationException) { }
        finally { signInHelper.Dispose(); signInHelper = null; }
    }

    internal object DesktopStatus(VerifiedProcessIdentity caller, string pipe)
    {
        lock (sync)
        {
            var console = ReadServiceConsole();
            bool verified = workerIdentity is { SessionId: 0 } owner && worker is { HasExited: false } &&
                serviceConsole.RegisteredPipe is { } transport &&
                transport.DesktopProcess == caller && transport.Name == pipe && transport.NetworkProcessId == owner.ProcessId &&
                caller.UserSid == configuration.RegisteredUserSid && console.UserSid == caller.UserSid && Enabled;
#if RD_NATIVE_DESKTOP
            int state = NativeConsole.Current(caller.SessionId, console.Id, Volatile.Read(ref loggedOffSession),
                verified ? 1 : 0, ownerRelayConnected ? 1 : 0);
            return new { current = state is 1 or 2, relayConnected = state == 2 };
#else
            bool current = verified && caller.SessionId == console.Id && Volatile.Read(ref loggedOffSession) != caller.SessionId;
            return new { current, relayConnected = current && ownerRelayConnected };
#endif
        }
    }

#if !RD_NATIVE_DESKTOP
    internal static bool NeedsSignInHelper(ReceiverMode mode, bool running) =>
        !running && mode is ReceiverMode.SignedOut or ReceiverMode.LockScreen;
#endif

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
                bool? watching = caller.SessionId == 0
                    ? args.TryGetProperty("watchVideo", out var watch) && watch.ValueKind == JsonValueKind.True : null;
#if RD_NATIVE_DESKTOP
                ObserveConsole(console, mode, watching);
                if (previous != serviceConsole || NextHelper(mode, console.Id) != NativeConsole.Launch.None)
#else
                bool leased = ObserveConsole(console, mode, watching);
                if (previous != serviceConsole || NeedsSignInHelper(mode, signInHelper != null) ||
                    warmup?.Needed(mode, signInHelper != null, Environment.TickCount64) == true)
#endif
                    RequestConsoleScan();
                var change = Volatile.Read(ref consoleChange);
#if RD_NATIVE_DESKTOP
                if (caller.SessionId != 0 && caller != signInTransport?.DesktopProcess) break;
                long now = Environment.TickCount64;
                var plan = NativeConsole.Attach(video, now, mode, console.Id, caller.SessionId, signInTransport != null ? 1 : 0,
                    change?.IsFresh(now) == true ? change.SessionId : 0, change?.SignedOut == true ? 1 : 0);
                var transitionTransport = plan.HasFlag(NativeConsole.Attachment.Video) ? signInTransport : null;
                var transitionChange = plan.HasFlag(NativeConsole.Attachment.Transition) ? change : null;
                if (caller.SessionId != 0)
                {
                    if (!plan.HasFlag(NativeConsole.Attachment.Helper)) break;
                    return new { active = true, lockScreenOnly = plan.HasFlag(NativeConsole.Attachment.LockOnly),
                        desktopTransport = signInTransport, transitionChange, transitionDeadline = transitionTransport != null ? videoDeadline : 0 };
                }
                if (!plan.HasFlag(NativeConsole.Attachment.Owner)) break;
#else
                var transitionTransport = leased ? signInTransport : null;
                var transitionChange = transitionTransport != null && change != null && change.IsFresh(Environment.TickCount64) &&
                    (change.SessionId == console.Id || change.SignedOut && mode == ReceiverMode.SignedOut) ? change : null;
                if (caller.SessionId != 0)
                {
                    if (caller.SessionId != console.Id || caller != signInTransport?.DesktopProcess ||
                        (mode is not (ReceiverMode.SignedOut or ReceiverMode.LockScreen) && !leased)) break;
                    return new { active = true, lockScreenOnly = mode != ReceiverMode.SignedOut,
                        desktopTransport = signInTransport, transitionChange, transitionDeadline = leased ? videoDeadline : 0 };
                }
#endif
                if (args.TryGetProperty("ready", out var ready))
                {
                    Volatile.Write(ref presenceStartupDeadline, 0);
                    idleReceiver = ready.ValueKind == JsonValueKind.True ? caller : null;
                }
                ownerRelayConnected = args.TryGetProperty("relayConnected", out var relay) && relay.ValueKind == JsonValueKind.True;
                return new { active = true, serviceConsole, transitionTransport, transitionChange, videoSource,
                    standby = args.TryGetProperty("ready", out _) ? DrainStandby() : null,
                    consoleChange =
#if RD_NATIVE_DESKTOP
                    plan.HasFlag(NativeConsole.Attachment.ChangeNotice) &&
#else
                    change?.AppliesTo(mode, console.Id, Environment.TickCount64) == true &&
#endif
                    (mode == ReceiverMode.SignedOut || InteractiveProcessLauncher.IsConsoleUnlocked(console.Id, console.UserSid!)) ? change : null };
            }
            finally { Monitor.Exit(sync); }
        }
        return new { active = false };
    }
}
