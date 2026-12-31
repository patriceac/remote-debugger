using System.Diagnostics;
using System.Security.AccessControl;
using System.Security.Cryptography.X509Certificates;
using System.Security.Principal;
using SessionChangeReason = System.ServiceProcess.SessionChangeReason;
using System.Text.Json;
using Microsoft.Win32;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record UnattendedProfile(bool Enabled, byte[]? Certificate = null,
    InternetSettings? Internet = null, byte[]? Invitation = null, string DesktopRoot = "", string RegisteredUserSid = "")
{
    internal UnattendedProfile WithoutSecrets() => Internet == null ? this : this with { Internet = Internet.WithoutSecrets() };

    internal void Validate()
    {
        if (!Enabled) return;
        if (!Path.IsPathFullyQualified(DesktopRoot)) throw new InvalidDataException("The desktop data directory is required.");
        if (Certificate is not { Length: > 0 and <= 16384 } || Invitation is not { Length: > 0 and <= 2048 } || Internet == null)
            throw new InvalidDataException("Unattended support requires an unlocked private setup and a device identity.");
        Internet.Validate();
        using var certificate = new X509Certificate2(Certificate, (string?)null, X509KeyStorageFlags.EphemeralKeySet);
        using var key = certificate.GetRSAPrivateKey();
        if (key == null) throw new InvalidDataException("The device identity has no RSA private key.");
        var invitation = JsonSerializer.Deserialize<JsonElement>(Invitation);
        _ = InternetSettings.SessionId(invitation.Str("id"));
        if (!PairingExchange.ValidHash(invitation.Str("key"))) throw new InvalidDataException("Invalid private invitation.");
    }
}

internal sealed record DesktopHandoff(string Fingerprint, string GrantHash, string ControllerHash, string BinaryHash,
    DateTimeOffset ExpiresUtc, bool UpdateOnly, string? AcceptedRestartTicketHash = null, DateTimeOffset? StartedUtc = null,
    string? ControllerFingerprint = null, string? MobileKey = null, long DesktopGeneration = 0, bool LockScreenOnly = false);

internal sealed record DesktopTransport(string Name, string Proof, int NetworkProcessId, VerifiedProcessIdentity DesktopProcess,
    string? BootId = null, bool ServiceOwned = false, bool UserTools = false, string? PendingRestartBinding = null);

internal sealed record ServiceConsole(long Generation, ReceiverMode Mode, int SessionId, DesktopTransport? Transport)
{
    // Only the broker remembers the user's listener while Windows owns the lock screen.
    // The network worker receives just the active pipe and grants each generation separately.
    private DesktopTransport? parked { get; init; }
    internal DesktopTransport? RegisteredPipe => Mode == ReceiverMode.Registered ? Transport : parked;
    internal bool IsRegisteredLogin(long generation, int session) =>
        Mode == ReceiverMode.Registered && generation > 0 && Generation == generation && session > 0 && SessionId == session;
    internal ServiceConsole WithRegisteredPipe(DesktopTransport? pipe) =>
        Mode == ReceiverMode.LockScreen ? this with { parked = pipe } : this with { Transport = pipe };

    internal ServiceConsole Observe(ReceiverMode mode, int session, bool loginChanged)
    {
        bool sameLogin = !loginChanged && SessionId == session;
        if (sameLogin && Mode == mode) return this;
        var next = new ServiceConsole(Generation + 1, mode, session, null);
        return sameLogin && mode is ReceiverMode.Registered or ReceiverMode.LockScreen
            ? next.WithRegisteredPipe(RegisteredPipe) : next;
    }
}

internal static class UnattendedSupport
{
    internal const string SystemSid = "S-1-5-18";
    internal static string Root => Path.Combine(SupportPlatformPaths.StateDirectory, "Unattended");
    internal static string ProfilePath => Path.Combine(Root, "profile.dpapi");
    internal static bool IsWorker { get; private set; }
    internal static bool ServiceDesktopWorker { get; private set; }
    internal static bool IsPresence { get; private set; }
    private static int lockScreenSession;
    internal static int? LockScreenSession => Volatile.Read(ref lockScreenSession) is > 0 and var id ? id : null;
    internal static void SetLockScreenSession(int? session) => Volatile.Write(ref lockScreenSession, session ?? 0);
    internal static bool IsLockScreenOnly => LockScreenSession.HasValue;
    internal static bool ScreenOnly => IsPresence || IsLockScreenOnly;
    private static WindowsConsoleChange? consoleChange;
    internal static WindowsConsoleChange? ConsoleChange => Volatile.Read(ref consoleChange) is { } change &&
        change.IsFresh(Environment.TickCount64) ? change : null;
    private static WindowsConsoleChange? transitionChange;
    private static DesktopTransport? transitionTransport;
    private static long transitionDeadline;
    internal static long TransitionDeadline => Volatile.Read(ref transitionDeadline);
    internal static DesktopTransport? TransitionTransport => Volatile.Read(ref transitionTransport);
    internal static volatile string VideoSource = "starting";
    internal static WindowsConsoleChange? TransitionChange => Volatile.Read(ref transitionChange) is { } change &&
        change.IsFresh(Environment.TickCount64) ? change : null;
    private static void ReadConsoleChange(JsonElement state)
    {
        T? Read<T>(string key) where T : class => state.TryGetProperty(key, out var value) && value.ValueKind == JsonValueKind.Object
            ? value.Deserialize<T>(Json.Options) : null;
        Volatile.Write(ref consoleChange, Read<WindowsConsoleChange>("consoleChange"));
        Volatile.Write(ref transitionChange, Read<WindowsConsoleChange>("transitionChange"));
        Volatile.Write(ref transitionDeadline, state.Long("transitionDeadline"));
        Volatile.Write(ref transitionTransport, IsPresence ? Read<DesktopTransport>("transitionTransport") : null);
        if (IsPresence) VideoSource = state.Str("videoSource", "unknown");
    }
    internal static DesktopHandoff? PendingHandoff { get; private set; }
    private static DesktopTransport? pendingTransport;
    private static DesktopTransport? desktop;
    private static bool desktopPending;
    internal static DesktopTransport? Desktop => Volatile.Read(ref desktop);
    internal static bool DesktopPending => Volatile.Read(ref desktopPending);
    internal static RestartAuthorization? ReturningRestart { get; private set; }
    internal static string? CancelledRestartId { get; private set; }
    internal static DesktopHandoff? TakeHandoff()
    {
        var saved = PendingHandoff;
        PendingHandoff = null;
        return saved;
    }

    internal static DesktopTransport? TakeDesktopTransport() => Interlocked.Exchange(ref pendingTransport, null);
    internal static bool HasDesktopTransport => Volatile.Read(ref pendingTransport) != null;
    internal static bool HasRegisteredTransport(VerifiedProcessIdentity self) =>
        PendingHandoff == null && ConsoleShare.RegisteredTransport(Volatile.Read(ref pendingTransport), self);

    internal static async Task ReleaseDesktopAsync(CancellationToken ct = default, bool end = false) =>
        await SupportPlatform.BrokerCallAsync("unattended.releaseDesktop", new { end }, ct);

    private static readonly SemaphoreSlim configurationGate = new(1, 1);
    private static (string Root, bool Enabled)? pendingConfiguration;

    internal static Task ConfigureAsync(string root, bool enabled, CancellationToken ct = default) =>
        ApplyConfigurationAsync((root, enabled), ct);

#if RD_NATIVE_DESKTOP
    [System.Runtime.InteropServices.DllImport("kernel32.dll")]
    private static extern nint GetStdHandle(int standardHandle);

    // The broker accepts only the registered application. Authenticate the
    // native desktop on its inherited pipe before synchronizing its saved choice.
    internal static int SyncPreference()
    {
        try
        {
            if (!NativeStandby.Trial || !NativeStandby.Installed ||
                !string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase))
                return 2;
            using var pipe = new Microsoft.Win32.SafeHandles.SafePipeHandle(GetStdHandle(-10), ownsHandle: false);
            if (pipe.IsInvalid || !SupportPipeIdentity.GetNamedPipeServerProcessId(pipe, out uint pid)) return 2;
            var desktop = ProcessIdentity.Capture(checked((int)pid));
            var self = ProcessIdentity.Capture(Environment.ProcessId);
            if (desktop.SessionId != self.SessionId || desktop.UserSid != self.UserSid ||
                !SupportInstaller.UpdateGuard.UsesTrialDesktop(desktop.ExecutablePath, false)) return 2;
            string root = Vault.DefaultRoot;
            if (!SupportInstaller.UpdateGuard.CanOpenTrial() || !new UpdateAdminStore(root).CanControl || NativeStandby.Busy)
                return 3;
            ConfigureAsync(root, AdminMaintenancePreference.Load(root)).GetAwaiter().GetResult();
            return 0;
        }
        catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); return 1; }
    }
#endif

    internal static Task ReplayConfigurationAsync(CancellationToken ct = default) =>
        ApplyConfigurationAsync(null, ct);

    private static async Task ApplyConfigurationAsync((string Root, bool Enabled)? request, CancellationToken ct)
    {
        await configurationGate.WaitAsync(ct);
        try
        {
            // Defer enabling even when the previous broker is still running. A disable
            // supersedes any queued enable immediately. Recheck removal on replay.
            if (request != null) pendingConfiguration = request;
            if (pendingConfiguration is not { } next || next.Enabled && UpdateTrial.IsPending) return;
            if (CreateProfile(next.Root, next.Enabled) is { } profile)
                await SupportPlatform.BrokerCallAsync("unattended.configure", profile, ct);
            pendingConfiguration = null;
        }
        finally { configurationGate.Release(); }
    }

    internal static UnattendedProfile? CreateProfile(string root, bool enabled)
    {
        var settings = enabled ? InternetSettings.Load(root) : null;
        // An unconfigured Windows account has no machine setting to publish.
        if (enabled && settings == null) return null;
        return settings != null && !PrivateAccess.IsRemoved(root, settings)
            ? new UnattendedProfile(true, Vault.Read(Path.Combine(root, "identity.pfx.dpapi")), settings,
                Vault.Read(Path.Combine(root, "internet-invitation.dpapi")), Path.GetFullPath(root))
            : new UnattendedProfile(false);
    }

    internal static bool UsesMachineReceiver(string root) =>
        string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase) &&
        !File.Exists(Path.Combine(root, "internet.dpapi")) && SupportInstaller.HasMachineUpdater;

    internal static async Task ClaimDesktopAsync(string root, CancellationToken ct = default)
    {
        if (!File.Exists(SupportPlatformPaths.ConfigurationPath) || UsesMachineReceiver(root)) return;
        // Older installed brokers are upgraded by the normal preparation flow.
        try
        {
            var result = await SupportPlatform.BrokerCallAsync("unattended.claim", new { }, ct);
            CancelledRestartId = result.TryGetProperty("cancelledRestartId", out var cancelled) ? cancelled.GetString() : null;
            PendingHandoff = result.TryGetProperty("handoff", out var value) && value.ValueKind == JsonValueKind.Object
                ? value.Deserialize<DesktopHandoff>(Json.Options) : null;
            pendingTransport = result.TryGetProperty("desktopTransport", out var transport) && transport.ValueKind == JsonValueKind.Object
                ? transport.Deserialize<DesktopTransport>(Json.Options) : null;
            if (PendingHandoff != null && !AgentServer.ValidPrivateIdentity(PendingHandoff.ControllerFingerprint))
            {
                if (pendingTransport != null) await ReleaseDesktopAsync(ct);
                pendingTransport = null; PendingHandoff = null;
            }
            if (new UpdateAdminStore(root).IsAdmin && !AdminMaintenancePreference.Load(root) ||
                InternetSettings.Load(root) is { } settings && PrivateAccess.IsRemoved(root, settings))
            {
                await ConfigureAsync(root, false, ct);
                pendingTransport = null;
            }
        }
        catch (RemoteOperationException ex) when (ex.Code == "broker_invalid_request") { }
    }

    // The Windows container retains the live AgentServer and authenticated
    // broker channel. No handoff, restart secret or transport crosses the ABI.
    internal sealed class Worker : IDisposable
    {
        private readonly CancellationTokenSource lifetime = new();
        private AgentServer? agent;
        private JsonElement initial;

        internal int Attach(int session, bool desktopWorker)
        {
            using var user = WindowsIdentity.GetCurrent();
            if (!user.IsSystem || !string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable,
                    StringComparison.OrdinalIgnoreCase)) return 3;
            IsPresence = session == 0;
            ServiceDesktopWorker = desktopWorker;
            if (desktopWorker)
            {
                _ = Task.Run(() => ExecutableIdentity.Sha256);
                Json.Options.MakeReadOnly(populateMissingResolver: true);
                _ = Task.Run(() =>
                {
                    _ = Json.Options.GetTypeInfo(typeof(DesktopHandoff));
                    _ = Json.Options.GetTypeInfo(typeof(Request));
                    _ = Json.Options.GetTypeInfo(typeof(Reply));
                });
            }
            initial = SupportPlatform.BrokerCallAsync("unattended.attach", new { }, lifetime.Token).GetAwaiter().GetResult();
            if (!initial.GetProperty("active").GetBoolean()) return 0;
            ReadConsoleChange(initial);
            if (initial.TryGetProperty("lockScreenOnly", out var locked) && locked.GetBoolean()) SetLockScreenSession(session);
            if (desktopWorker)
            {
                var target = initial.GetProperty("desktopTransport").Deserialize<DesktopTransport>(Json.Options);
                if (IsPresence || target is not { ServiceOwned: true } ||
                    target.DesktopProcess != ProcessIdentity.Capture(Environment.ProcessId)) return 3;
                pendingTransport = target;
            }
            if (initial.TryGetProperty("restart", out var restart) && restart.ValueKind == JsonValueKind.Object)
                ReturningRestart = restart.Deserialize<RestartAuthorization>(Json.Options);
            return 1;
        }

        internal readonly record struct State(bool Stopped, bool Connected = false, bool Listening = false, bool Paired = false);
        private State Current => lifetime.IsCancellationRequested ? new(true) :
            new(false, IsPresence && agent!.Session.Connected, agent!.IsListening, agent.Paired);

        internal State Start()
        {
            IsWorker = true;
            System.Windows.Forms.Application.SetHighDpiMode(System.Windows.Forms.HighDpiMode.PerMonitorV2);
            agent = new AgentServer(Root, enableInternet: pendingTransport == null, reuseInvitation: true);
            agent.TerminationRequested += _ => lifetime.Cancel();
            ReadServiceConsole(initial, agent);
            initial = default;
            agent.Start();
            return Current;
        }

        internal State Wait()
        {
            lifetime.Token.WaitHandle.WaitOne(1000);
            return Current;
        }

        internal State Publish(bool watch)
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
            timeout.CancelAfter(TimeSpan.FromSeconds(5));
            try { return PublishHandoffAsync(agent!, timeout.Token, watch).GetAwaiter().GetResult() ? Current : new(true); }
            catch (OperationCanceledException) when (lifetime.IsCancellationRequested) { return new(true); }
        }

        public void Dispose()
        {
            if (lifetime.IsCancellationRequested)
            {
                using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5));
                try { SupportPlatform.BrokerCallAsync("unattended.attach", new { handoff = (DesktopHandoff?)null }, timeout.Token).GetAwaiter().GetResult(); }
                catch (Exception) { }
            }
            agent?.Dispose();
            lifetime.Dispose();
        }
    }

#if !RD_NATIVE_DESKTOP
    [System.Runtime.InteropServices.DllImport("kernel32.dll")]
    private static extern bool SetProcessShutdownParameters(uint level, uint flags);

    internal static Task<int> RunAsync() => Task.Run(() =>
    {
        var args = Environment.GetCommandLineArgs();
        if (args.Contains("--update-transaction")) return 2;
        if (!ProcessIdentity.ProcessIdToSessionId(Environment.ProcessId, out int session) ||
            (session == 0) != args.Contains("--console-presence")) return 3;
        using var worker = new Worker();
        try
        {
            int code = worker.Attach(session, args.Contains("--service-desktop"));
            if (code != 1) return code;
            if (ServiceDesktopWorker) _ = SetProcessShutdownParameters(0x100, 0);
            var state = worker.Start();
            while (!state.Stopped)
            {
                bool watch = IsPresence && state.Connected;
                if (!watch && !(IsPresence && NativeStandby.Installed)) state = worker.Wait();
                if (state.Stopped || IsPresence && !state.Listening && !state.Paired) break;
                state = worker.Publish(watch);
            }
            return 0;
        }
        catch (Exception ex) { Trace.WriteLine("Unattended agent stopped: " + ex.GetType().Name); return 2; }
    });
#endif
    private static int transitionPrepared;
    private static void ReadServiceConsole(JsonElement state, AgentServer agent)
    {
        if (IsPresence && state.TryGetProperty("serviceConsole", out var value))
            agent.ObserveServiceConsole(value.Deserialize<ServiceConsole>(Json.Options) ?? throw new InvalidDataException());
        else if (ServiceDesktopWorker && TransitionDeadline > Environment.TickCount64 &&
            Interlocked.Exchange(ref transitionPrepared, 1) == 0)
            _ = Task.Run(AgentServer.PrepareTransitionCapture);
    }

    internal static async Task<bool> PublishHandoffAsync(AgentServer agent, CancellationToken ct, bool watch = false)
    {
#if RD_NATIVE_DESKTOP
        int plan = NativeHandoff.Plan((IsPresence ? 1 : 0) | (agent.IsListening ? 2 : 0) | (agent.SupportEnabled ? 4 : 0) |
            (agent.Paired ? 8 : 0) | (watch ? 16 : 0) | (agent.AwaitingDesktop ? 32 : 0) |
            (NativeStandby.Installed ? 64 : 0) | (agent.WatchingConsoleVideo ? 128 : 0));
#endif
        var state = await SupportPlatform.BrokerCallAsync("unattended.attach", new
        {
            handoff = ScreenOnly || agent.UsesDesktopTransport ? null : agent.DesktopHandoff(),
            relayConnected = agent.Internet?.Connected == true,
#if RD_NATIVE_DESKTOP
            ready = (plan & 1) != 0, watchVideo = (plan & 2) != 0, watchMs = plan >> 2
#else
            ready = ShowIdleTray(IsPresence, agent.IsListening, agent.SupportEnabled, agent.Paired),
            watchVideo = IsPresence && watch && agent.WatchingConsoleVideo,
            watchMs = watch ? agent.AwaitingDesktop ? 25 : 150 : IsPresence && NativeStandby.Installed ? 1000 : 0
#endif
        }, ct);
        if (state.TryGetProperty("shuttingDown", out var ending) && ending.ValueKind == JsonValueKind.True)
        {
            agent.NotifyWindowsShutdown();
            return false;
        }
        ReadConsoleChange(state);
        if (IsPresence || agent.UsesDesktopTransport) ReadServiceConsole(state, agent);
        else
        {
            if (state.TryGetProperty("desktopPending", out var pending) && pending.ValueKind == JsonValueKind.True)
                Volatile.Write(ref desktopPending, true);
            if (state.TryGetProperty("desktopTransport", out var transport) && transport.ValueKind == JsonValueKind.Object)
                Volatile.Write(ref desktop, transport.Deserialize<DesktopTransport>(Json.Options));
        }
        if (state.TryGetProperty("standby", out var incoming) && incoming.ValueKind == JsonValueKind.Array)
            agent.ReceiveFromStandby(incoming);
        return state.GetProperty("active").GetBoolean();
    }

#if RD_NATIVE_DESKTOP
    private delegate int HandoffPlan(int flags);
    private static class NativeHandoff
    {
        internal static readonly HandoffPlan Plan = NativeFrames.Export<HandoffPlan>("rd_handoff_plan");
    }
#else
    internal static bool ShowIdleTray(bool presence, bool listening, bool enabled, bool paired) =>
        presence && listening && enabled && !paired;
#endif
}

internal enum ReceiverMode { Disabled, Registered, SignedOut, Presence, LockScreen }

internal sealed partial class UnattendedSupportHost(SupportConfiguration configuration, CancellationToken lifetime, ConsoleShareBroker shares) : IDisposable
{
    private readonly object sync = new();
    private Process? worker;
    private VerifiedProcessIdentity? workerIdentity;
    private volatile VerifiedProcessIdentity? idleReceiver;
    private long presenceStartupDeadline;
    private (int Session, string Sid, CancellationTokenSource Stop, Task Running)? tray;
    private long nextTrayAttempt;
    private UnattendedProfile? profile;
    private bool profileNeedsMigration;
    private long nextProfileRead;
    private int disposed;
    private int stopping;
    private DesktopHandoff? handoff;
    private RestartAuthorization? workerRestart;
    private DesktopTransport? desktopTransport;
    private WindowsConsoleChange? consoleChange;
    // Keep an attempted startup tied to the active login, even after an explicit Quit.
    private (int Id, string? UserSid) lastConsole;
    private bool desktopStarted = true;
    internal Func<bool> UpdateActive { get; set; } = () => false;
    internal Func<RestartAuthorization?> ReturningRestart { get; set; } = () => null;
    internal Func<int, RestartAuthorization?> ReturnedRestart { get; set; } = _ => null;
    internal bool Enabled => profile is { Enabled: true, Internet: { } settings } &&
        !PrivateAccess.IsRemoved(UnattendedSupport.Root, settings);
    internal string? SharingScope => WindowsSharing.Scope(profile?.Internet, AgentServer.StoredFingerprint(UnattendedSupport.Root));

    internal void Initialize()
    {
        SecureStateDirectory();
        LoadProfile();
    }

    private void LoadProfile()
    {
        nextProfileRead = Environment.TickCount64 + 30_000;
        if (File.Exists(UnattendedSupport.ProfilePath))
        {
            try
            {
                var saved = JsonSerializer.Deserialize<UnattendedProfile>(Vault.Read(UnattendedSupport.ProfilePath), Json.Options);
                var candidate = saved?.WithoutSecrets();
                candidate?.Validate();
                if (candidate?.RegisteredUserSid != configuration.RegisteredUserSid) return;
                profile = candidate;
                profileNeedsMigration = profile != null && profile != saved;
            }
            catch (Exception ex) { profile = null; Trace.WriteLine("Unattended setup unavailable: " + ex.GetType().Name); }
        }
    }

    internal void CommitMigration()
    {
        lock (sync)
        {
            if (profile == null || UpdateTrial.IsPending) return;
            InternetSettings.CommitMigration(UnattendedSupport.Root);
            if (!profileNeedsMigration) return;
            Vault.Save(UnattendedSupport.ProfilePath, JsonSerializer.SerializeToUtf8Bytes(profile, Json.Options));
            profileNeedsMigration = false;
        }
    }

#if RD_NATIVE_DESKTOP
    internal Task Start() => NativeSupervisor.Watch(lifetime, consoleChanged, ScanConsole);
    private readonly AutoResetEvent consoleChanged = new(false);
#else
    internal void Start() => _ = Task.Run(WatchAsync);
    private readonly SemaphoreSlim consoleChanged = new(0, 1);
#endif
    private readonly SemaphoreSlim desktopChanged = new(0, 1);
    private volatile bool shuttingDown;
    private VerifiedProcessIdentity? shutdownOwner;
    internal bool NotifyShutdown(VerifiedProcessIdentity? desktop)
    {
        // A desktop may only notify its current authenticated network owner.
        // Only the Service Control Manager can permanently stop supervision.
        if (desktop == null) shuttingDown = true;
        else
        {
            var current = Volatile.Read(ref serviceConsole);
            if (desktop.UserSid != configuration.RegisteredUserSid || current.SessionId != desktop.SessionId ||
                desktop.SessionId != InteractiveProcessLauncher.ActiveConsoleSessionId ||
                current.Transport is { } transport && transport.DesktopProcess != desktop) return false;
            Volatile.Write(ref shutdownOwner, Volatile.Read(ref workerIdentity));
        }
        NotifyDesktopChange();
        if (desktop != null || Volatile.Read(ref workerIdentity)?.SessionId != 0) return true;
        // Keep the authenticated control pipe available until the network
        // worker has sent its last packet, even when nobody is signed in.
        try { Volatile.Read(ref worker)?.WaitForExit(700); }
        catch (InvalidOperationException) { }
        return true;
    }

    private void NotifyDesktopChange()
    {
        try { desktopChanged.Release(); }
        catch (SemaphoreFullException) { } // The network worker already has a pending wake.
    }
    internal void NoteSessionChange(SupportSessionChange change)
    {
#if RD_NATIVE_DESKTOP
        var action = NativeSupervisor.SessionEvent(change, Volatile.Read(ref serviceConsole));
        if (action == NativeSupervisor.Change.Ignore) return;
        if (action == NativeSupervisor.Change.ActiveLogoff) Interlocked.Exchange(ref loggedOffSession, change.SessionId);
        if (action is NativeSupervisor.Change.Logon or NativeSupervisor.Change.Logoff or NativeSupervisor.Change.ActiveLogoff)
            Volatile.Write(ref consoleChange, new WindowsConsoleChange(change.SessionId, Environment.TickCount64,
                action != NativeSupervisor.Change.Logon, Guid.NewGuid().ToString("N")));
        else if (action == NativeSupervisor.Change.Clear) Volatile.Write(ref consoleChange, null);
#else
        if (change.SessionId <= 0) return;
        var active = Volatile.Read(ref serviceConsole);
        if (change.Reason == SessionChangeReason.SessionLogoff && active.SessionId == change.SessionId &&
            active.Mode is ReceiverMode.Registered or ReceiverMode.Presence or ReceiverMode.LockScreen)
            Interlocked.Exchange(ref loggedOffSession, change.SessionId);
        if (change.Reason is SessionChangeReason.SessionLogoff or SessionChangeReason.SessionLogon)
            Volatile.Write(ref consoleChange, new WindowsConsoleChange(change.SessionId, Environment.TickCount64,
                change.Reason == SessionChangeReason.SessionLogoff, Guid.NewGuid().ToString("N")));
        else if (change.Reason is SessionChangeReason.SessionLock or SessionChangeReason.SessionUnlock)
            Volatile.Write(ref consoleChange, null);
#endif
        RequestConsoleScan();
        NotifyDesktopChange();
    }

    private void RequestConsoleScan()
    {
#if RD_NATIVE_DESKTOP
        try { consoleChanged.Set(); }
        catch (ObjectDisposedException) { } // A helper exited after the watcher stopped.
#else
        try { consoleChanged.Release(); }
        catch (SemaphoreFullException) { } // A rescan is already pending.
#endif
    }

    internal static ReceiverMode ReceiverFor(bool enabled, int session, string? user, string owner, bool isPrivate, bool? locked)
    {
#if RD_NATIVE_DESKTOP
        return NativeSupervisor.ReceiverFor(enabled, session, user, owner, isPrivate, locked);
#else
        if (!enabled || session <= 0) return ReceiverMode.Disabled;
        if (user == null) return ReceiverMode.SignedOut;
        // A locked account still has a user token, including the registered account.
        if (isPrivate && user.Length > 0 && locked == true) return ReceiverMode.LockScreen;
        if (user == owner) return ReceiverMode.Registered;
        return isPrivate && user.Length > 0 ? ReceiverMode.Presence : ReceiverMode.Disabled;
#endif
    }

    private ReceiverMode ReceiverFor((int Id, string? UserSid) console) =>
        ReceiverFor(Enabled, console.Id, console.UserSid, configuration.RegisteredUserSid, profile?.Internet?.IsProtected == true,
            console.UserSid != null && profile?.Internet?.IsProtected == true
                ? InteractiveProcessLauncher.SessionLocked(console.Id) : null);

    // Both kinds of pipe-only sign-in helper have the same strict broker allowlist.
    internal bool IsLockScreenWorker(VerifiedProcessIdentity caller) => caller.SessionId > 0 &&
        caller.UserSid == UnattendedSupport.SystemSid && !IsWorkerIdentity(caller, Volatile.Read(ref workerIdentity));

    internal bool IsCurrentSignInHelper(VerifiedProcessIdentity caller) =>
        Volatile.Read(ref serviceConsole) is { Mode: ReceiverMode.SignedOut or ReceiverMode.LockScreen, Transport: { } active } &&
        active.DesktopProcess == caller && caller.SessionId == InteractiveProcessLauncher.ActiveConsoleSessionId;

    internal static bool IsWorkerIdentity(VerifiedProcessIdentity actual, VerifiedProcessIdentity? expected) =>
#if RD_NATIVE_DESKTOP
        NativeBrokerIdentity.IsWorker(actual, expected);
#else
        expected != null && actual == expected && actual.UserSid == UnattendedSupport.SystemSid && actual.SessionId >= 0;
#endif

    internal static bool PresenceStartupTimedOut(long deadline, long now) => deadline != 0 && now >= deadline;

    internal bool Owns(VerifiedProcessIdentity identity)
    {
        bool Matches() => Volatile.Read(ref disposed) == 0 && (IsWorkerIdentity(identity, Volatile.Read(ref workerIdentity)) ||
            IsWorkerIdentity(identity, Volatile.Read(ref signInIdentity)));
        if (Matches()) return true;
        // A newly started child can reach the pipe before Process.Start's caller records its PID.
        if (identity.UserSid != UnattendedSupport.SystemSid || Volatile.Read(ref stopping) != 0 ||
            !string.Equals(identity.ExecutablePath, configuration.RegisteredApplicationPath, StringComparison.OrdinalIgnoreCase) ||
            !Monitor.TryEnter(sync, 1500)) return false;
        try { return Matches(); }
        finally { Monitor.Exit(sync); }
    }

    internal object Configure(VerifiedProcessIdentity caller, JsonElement args)
    {
        if (caller.UserSid != configuration.RegisteredUserSid)
            throw new UnauthorizedAccessException("Only the registered desktop user can configure unattended support.");
        var updated = args.Deserialize<UnattendedProfile>(Json.Options)?.WithoutSecrets() ?? throw new InvalidDataException("Missing unattended setup.");
        updated.Validate();
        updated = updated with { RegisteredUserSid = caller.UserSid };
        lock (sync)
        {
            if (!updated.Enabled && profile is { Enabled: false } || updated.Enabled && profile is { Enabled: true } current &&
                updated.Internet == current.Internet && updated.RegisteredUserSid == current.RegisteredUserSid &&
                string.Equals(updated.DesktopRoot, current.DesktopRoot, StringComparison.OrdinalIgnoreCase) &&
                updated.Certificate!.AsSpan().SequenceEqual(current.Certificate) &&
                updated.Invitation!.AsSpan().SequenceEqual(current.Invitation))
                return new { enabled = updated.Enabled };
            StopWorker();
            handoff = null;
            SecureStateDirectory();
            // All credentials are re-encrypted for SYSTEM under a SYSTEM/admin-only ACL.
            Vault.Save(UnattendedSupport.ProfilePath, JsonSerializer.SerializeToUtf8Bytes(updated, Json.Options));
            if (updated.Enabled)
            {
                Vault.Save(Path.Combine(UnattendedSupport.Root, "identity.pfx.dpapi"), updated.Certificate!);
                updated.Internet!.Save(UnattendedSupport.Root);
                Vault.Save(Path.Combine(UnattendedSupport.Root, "internet-invitation.dpapi"), updated.Invitation!);
                PrivateAccess.AcceptReplacement(UnattendedSupport.Root, updated.Internet);
            }
            profile = updated;
            profileNeedsMigration = false;
            // A live desktop can enroll while it owns both the listener and relay. It will
            // release them before claiming a pipe, or the next login will take over.
            directDesktop = updated.Enabled && updated.Internet?.IsProtected == true ? caller : null;
            return new { enabled = updated.Enabled };
        }
    }

    internal object Claim(VerifiedProcessIdentity caller)
    {
        if (caller.UserSid != configuration.RegisteredUserSid)
            throw new UnauthorizedAccessException("Only the registered user can take over the desktop agent.");
        lock (sync)
        {
            if (UpdateActive()) throw new InvalidOperationException("An unattended update is still finishing. Retry when it completes.");
            var cancelled = PrivilegedPowerManager.ReadCancelledRestart();
            var console = InteractiveProcessLauncher.ConsoleSession();
            if (console.Id != caller.SessionId || console.UserSid != configuration.RegisteredUserSid)
                return new { released = false };
            lastConsole = console;
            desktopStarted = true;
            directDesktop = null;
            string BindRestart(RestartAuthorization grant) =>
                grant.PendingBinding(AgentServer.StoredFingerprint(UnattendedSupport.Root)
                    ?? throw new UnauthorizedAccessException("Missing restart receiver identity."));
            object ClaimService(RestartAuthorization? pendingGrant)
            {
                EnsureConnection(console, ReceiverFor(console));
                var target = serviceConsole.RegisteredPipe;
                if (target != null && !DesktopIsAlive(target.DesktopProcess)) target = null;
                if (target != null && target.DesktopProcess != caller)
                    throw new UnauthorizedAccessException("A different desktop process owns this connection.");
                if (target == null)
                {
                    target = CreateServiceTransport(caller);
                    if (pendingGrant != null)
                        target = target with { BootId = WindowsBootIdentity.Current, PendingRestartBinding = BindRestart(pendingGrant) };
                }
                serviceConsole = serviceConsole.WithRegisteredPipe(target);
                NotifyDesktopChange();
                return new { released = false, desktopTransport = target, cancelledRestartId = cancelled?.OperationId };
            }
#if RD_NATIVE_DESKTOP
            if (NativeSupervisor.CheckJournal(NativeStandby.Installed, Enabled, NativeStandby.Busy,
                    workerIdentity?.SessionId == 0, worker is { HasExited: false }) &&
#else
            if (NativeStandby.Installed && Enabled && !NativeStandby.Busy &&
                (workerIdentity?.SessionId == 0 || worker is not { HasExited: false }) &&
#endif
                ReturnedRestart(console.Id) is { } early &&
                early.Pending(DateTimeOffset.UtcNow, cancelled))
                return ClaimService(early);
            if (UseServiceConnection(console.Id, ReceiverMode.Registered)) return ClaimService(null);
            var saved = workerIdentity?.SessionId == caller.SessionId ? handoff : null;
            if (saved != null && cancelled?.Revokes(saved) == true) saved = null;
            // Before power.resume there is no accepted handoff. Keep the network
            // worker and attach only the registered desktop's own pending restart.
            var pending = saved == null && Enabled && workerRestart?.Pending(DateTimeOffset.UtcNow, cancelled) == true
                ? workerRestart : null;
#if RD_NATIVE_DESKTOP
            if (workerIdentity is { } owner && NativeSupervisor.ReuseWorker(worker is { HasExited: false },
                console.Id == owner.SessionId, saved is { UpdateOnly: false } && saved.ExpiresUtc > DateTimeOffset.UtcNow, pending != null))
#else
            if ((saved is { UpdateOnly: false } && saved.ExpiresUtc > DateTimeOffset.UtcNow || pending != null) &&
                workerIdentity is { } owner && worker is { HasExited: false } &&
                console.Id == owner.SessionId)
#endif
            {
                if (desktopTransport is { } claimed && claimed.DesktopProcess != caller)
                    throw new UnauthorizedAccessException("A different desktop process owns this handoff.");
                var transport = desktopTransport ?? new DesktopTransport("RemoteDebugger.Desktop." + Guid.NewGuid().ToString("N"),
                    Convert.ToHexString(System.Security.Cryptography.RandomNumberGenerator.GetBytes(32)), owner.ProcessId, caller,
                    saved?.AcceptedRestartTicketHash != null || pending != null ? WindowsBootIdentity.Current : null,
                    PendingRestartBinding: pending == null ? null : BindRestart(pending));
                Volatile.Write(ref desktopTransport, transport);
                return new { released = false, handoff = saved, desktopTransport = transport, cancelledRestartId = cancelled?.OperationId };
            }
            StopWorker();
            handoff = null;
            if (NativeStandby.Installed && Enabled) return ClaimService(null);
            return new { released = true, handoff = saved, cancelledRestartId = cancelled?.OperationId };
        }
    }

    internal object ReleaseDesktop(VerifiedProcessIdentity caller, bool end = false)
    {
        lock (sync)
        {
#if RD_NATIVE_DESKTOP
            var action = NativeSupervisor.ReleaseDesktop(serviceConsole.Mode, workerIdentity?.SessionId == 0,
                caller.UserSid == configuration.RegisteredUserSid, caller == serviceConsole.RegisteredPipe?.DesktopProcess,
                caller == previousDesktop && Environment.TickCount64 < previousEndDeadline, end,
                desktopTransport != null, desktopTransport?.DesktopProcess == caller);
            if (NativeStandby.Installed && action is NativeSupervisor.Release.ClearPipe or NativeSupervisor.Release.Detach or NativeSupervisor.Release.Stop)
                desktopStarted = false;
            switch (action)
            {
                case NativeSupervisor.Release.None: break;
                case NativeSupervisor.Release.ClearPipe: serviceConsole = serviceConsole.WithRegisteredPipe(null); break;
                case NativeSupervisor.Release.Detach: DetachDesktop(); break;
                case NativeSupervisor.Release.Stop:
                case NativeSupervisor.Release.StopPrevious: StopWorker(); break;
                case NativeSupervisor.Release.StopHandoff: StopWorker(); handoff = null; break;
                case NativeSupervisor.Release.RejectHandoff: throw new UnauthorizedAccessException("This desktop does not own the handoff.");
                default: throw new UnauthorizedAccessException("This desktop does not own the connection.");
            }
#else
            if (workerIdentity?.SessionId == 0)
            {
                if (caller.UserSid != configuration.RegisteredUserSid)
                    throw new UnauthorizedAccessException("This desktop does not own the connection.");
                if (caller == serviceConsole.RegisteredPipe?.DesktopProcess)
                {
                    if (NativeStandby.Installed) desktopStarted = false;
                    if (end) StopWorker();
                    else if (serviceConsole.Mode == ReceiverMode.Registered) DetachDesktop();
                    else serviceConsole = serviceConsole.WithRegisteredPipe(null);
                }
                else if (end && caller == previousDesktop && Environment.TickCount64 < previousEndDeadline) StopWorker();
                return new { released = true };
            }
            if (desktopTransport == null) return new { released = true };
            if (desktopTransport?.DesktopProcess != caller) throw new UnauthorizedAccessException("This desktop does not own the handoff.");
            StopWorker();
            handoff = null;
#endif
            return new { released = true };
        }
    }

    internal async Task<object> AttachAsync(VerifiedProcessIdentity caller, JsonElement args, CancellationToken ct)
    {
        // Wait inside the existing authenticated pipe. WTS changes can now wake both
        // supervision and the paired worker, with a bounded fallback for lost events.
        if (caller.SessionId == 0 && (args.Int("watchMs") is 25 or 150 ||
            NativeStandby.Installed && args.Int("watchMs") == 1000) && Owns(caller))
            await desktopChanged.WaitAsync(args.Int("watchMs"), ct);
        if (!Owns(caller)) throw new UnauthorizedAccessException("Unrecognized unattended agent.");
        if (shuttingDown || caller.SessionId == 0 && Interlocked.Exchange(ref shutdownOwner, null) == caller && args.Int("watchMs") > 0)
            return new { active = false, shuttingDown = true };
        if (NativeStandby.Installed && caller.SessionId == 0 && args.TryGetProperty("prepareRegistered", out var generation))
        {
            lock (sync)
            {
                var activeConsole = ReadServiceConsole();
                bool preparing = !shuttingDown && stopping == 0 && disposed == 0 && IsWorkerIdentity(caller, workerIdentity) &&
                    serviceConsole.IsRegisteredLogin(generation.GetInt64(), activeConsole.Id) && ReceiverFor(activeConsole) == ReceiverMode.Registered &&
                    InteractiveProcessLauncher.IsConsoleUnlocked(activeConsole.Id, configuration.RegisteredUserSid) && !UpdateActive() &&
                    (DesktopIsAlive(serviceConsole.Transport?.DesktopProcess) || StartDesktop(activeConsole.Id, configuration.RegisteredUserSid, true));
                return new { preparing };
            }
        }
        if (caller.SessionId == 0 || !IsWorkerIdentity(caller, Volatile.Read(ref workerIdentity)))
            return AttachConnection(caller, args);
        var console = InteractiveProcessLauncher.ConsoleSession();
        var mode = ReceiverFor(console);
        var change = Volatile.Read(ref consoleChange);
        if (change?.AppliesTo(mode, console.Id, Environment.TickCount64) != true) change = null;
        bool publishing = args.TryGetProperty("handoff", out var value);
        if (publishing)
            Volatile.Write(ref handoff, value.ValueKind == JsonValueKind.Object ? value.Deserialize<DesktopHandoff>(Json.Options) : null);
#if RD_NATIVE_DESKTOP
        var plan = NativeSupervisor.Attachment(mode, console.Id, caller.SessionId, Volatile.Read(ref stopping) != 0,
            publishing, NativeStandby.Installed && args.TryGetProperty("ready", out _));
        bool signedOut = (plan & NativeSupervisor.Attach.SignIn) != 0;
        bool returning = (plan & NativeSupervisor.Attach.Desktop) != 0;
        bool active = signedOut || returning;
        bool drain = (plan & NativeSupervisor.Attach.Drain) != 0;
        bool restore = (plan & NativeSupervisor.Attach.Restore) != 0;
#else
        bool signedOut = mode == ReceiverMode.SignedOut;
        bool returning = mode == ReceiverMode.Registered;
        bool active = Volatile.Read(ref stopping) == 0 && console.Id == caller.SessionId && (signedOut || returning);
        bool drain = NativeStandby.Installed && active && args.TryGetProperty("ready", out _);
        bool restore = active && !publishing;
#endif
        NativeDelivery[]? standby = null;
        if (drain && Monitor.TryEnter(sync, 50))
        {
            try { if (caller == workerIdentity && stopping == 0) standby = DrainStandby(); }
            finally { Monitor.Exit(sync); }
        }
        RestartAuthorization? restart = null;
        if (restore)
        {
            if (Volatile.Read(ref workerRestart) is { } issued)
            {
                if (issued.Pending(DateTimeOffset.UtcNow, PrivilegedPowerManager.ReadCancelledRestart())) restart = issued;
            }
            else if (signedOut) restart = ReturningRestart();
        }
        return new { active, desktopPending = active && returning,
            consoleChange = active && signedOut ? change : null, standby,
            desktopTransport = active && returning ? Volatile.Read(ref desktopTransport) : null,
            restart };
    }

    internal int LaunchReplacement(int sessionId, IReadOnlyList<string> arguments)
    {
        lock (sync)
        {
            var console = InteractiveProcessLauncher.ConsoleSession();
            if (ReceiverFor(console) != ReceiverMode.SignedOut || console.Id != sessionId)
                throw new InvalidOperationException("The signed-out console session changed during the update.");
            StopWorker();
            return LaunchWorker(sessionId, arguments);
        }
    }

    private int LaunchWorker(int sessionId, IReadOnlyList<string> arguments)
    {
        ResetDeliveries();
        Volatile.Write(ref stopping, 0);
        handoff = null;
        // The power journal is cleared as soon as the owner logs on. Retain the
        // boot-verified return only for this exact signed-out worker's lifetime.
        Volatile.Write(ref workerRestart, NativeStandby.Installed && sessionId > 0 &&
            arguments is ["--unattended-agent"] ? ReturningRestart() : null);
        if (sessionId != 0) desktopStarted = false;
        Volatile.Write(ref presenceStartupDeadline, sessionId == 0 ? Environment.TickCount64 + 45_000 : 0);
        // The machine advertises in the service session, outside every user's desktop.
        worker = sessionId == 0
            ? Process.Start(new ProcessStartInfo(configuration.RegisteredApplicationPath, "--unattended-agent --console-presence")
                { UseShellExecute = false, WorkingDirectory = SupportPlatformPaths.ProductDirectory })
                ?? throw new InvalidOperationException("Could not start machine presence.")
            : Process.GetProcessById(InteractiveProcessLauncher.StartUnattendedAgent(sessionId, arguments));
        Volatile.Write(ref workerIdentity, ProcessIdentity.Capture(worker.Id));
        return worker.Id;
    }

#if !RD_NATIVE_DESKTOP
    private async Task WatchAsync()
    {
        try
        {
            while (!lifetime.IsCancellationRequested && ScanConsole() != 0)
                await consoleChanged.WaitAsync(1000, lifetime);
        }
        catch (OperationCanceledException) when (lifetime.IsCancellationRequested) { }
    }
#endif

    // The Rust watcher calls this synchronously. Keep exceptions inside the host.
    private int ScanConsole()
    {
        try
        {
            lock (sync)
            {
                if (disposed != 0 || shuttingDown || lifetime.IsCancellationRequested) return 0;
                // A transient read failure at boot must not require the installer account to log in again.
                if (profile == null && Environment.TickCount64 >= nextProfileRead && !UpdateActive()) LoadProfile();
                if (!UpdateActive())
                {
                    var console = InteractiveProcessLauncher.ConsoleSession();
                    var mode = ReceiverFor(console);
                    bool returning = mode == ReceiverMode.Registered;
#if RD_NATIVE_DESKTOP
                    bool service = UseServiceConnection(console.Id, mode);
                    var plan = NativeSupervisor.Supervise(mode,
                        returning && directDesktop?.SessionId == console.Id && DesktopIsAlive(directDesktop),
                        service, worker != null, !service && worker is { HasExited: false } && workerIdentity?.SessionId == console.Id,
                        desktopStarted, !service && worker != null && desktopTransport != null && !DesktopIsAlive(desktopTransport.DesktopProcess));
                    if ((plan & NativeSupervisor.Worker.ClearDirect) != 0) directDesktop = null;
                    if ((plan & NativeSupervisor.Worker.EnsureService) != 0) EnsureConnection(console, mode);
                    if ((plan & NativeSupervisor.Worker.Stop) != 0) StopWorker();
                    if ((plan & NativeSupervisor.Worker.Launch) != 0) LaunchWorker(console.Id, ["--unattended-agent"]);

                    // Worker replacement may change desktopStarted. Sample after applying it.
                    bool changed = console.Id > 0 && lastConsole != console;
                    var login = NativeSupervisor.Login(mode, changed, UpdaterEnrollment.Ready,
                        profile != null && console.UserSid == configuration.RegisteredUserSid, desktopStarted,
                        !NativeStandby.Installed || NativeStandby.Busy, console.UserSid is { Length: > 0 });
                    if (changed) lastConsole = console;
                    if ((login & NativeSupervisor.Desktop.Reset) != 0) desktopStarted = false;
                    if ((login & NativeSupervisor.Desktop.Start) != 0 && console.UserSid is { Length: > 0 } sid &&
                        InteractiveProcessLauncher.IsConsoleUnlocked(console.Id, sid))
                        StartDesktop(console.Id, sid, returning);
#else
                    if (!returning || directDesktop?.SessionId != console.Id || !DesktopIsAlive(directDesktop)) directDesktop = null;
                    if (UseServiceConnection(console.Id, mode))
                    {
                        if (directDesktop == null) EnsureConnection(console, mode);
                    }
                    else
                    {
                        bool run = mode == ReceiverMode.SignedOut;
                        if (worker != null && (worker.HasExited || workerIdentity?.SessionId != console.Id ||
                            !run && !returning || run && desktopStarted || desktopTransport != null && !DesktopIsAlive(desktopTransport.DesktopProcess)))
                            StopWorker();
                        if (worker == null && run) LaunchWorker(console.Id, ["--unattended-agent"]);
                    }
                    if (console.Id > 0 && lastConsole != console)
                    {
                        lastConsole = console;
                        // Enrolled PCs start at login even without the installer's per-user shortcut.
                        if (UpdaterEnrollment.Ready || returning) desktopStarted = false;
                    }
                    if ((!NativeStandby.Installed || NativeStandby.Busy) && !desktopStarted && console.UserSid is { Length: > 0 } sid &&
                        NeedsDesktop(mode, UpdaterEnrollment.Ready, profile != null && sid == configuration.RegisteredUserSid) &&
                        InteractiveProcessLauncher.IsConsoleUnlocked(console.Id, sid))
                        StartDesktop(console.Id, sid, returning);
#endif
                }
            }
        }
        catch (Exception ex) { Trace.WriteLine("Unattended supervision: " + ex.GetType().Name); }
        return 1;
    }

    // A healthy alternate login already has a service-owned receiver and status tray.
    // A disabled or revoked owner's profile must stay disabled.
    internal static bool NeedsDesktop(ReceiverMode mode, bool enrolled, bool hasOwnerProfile) =>
#if RD_NATIVE_DESKTOP
        (NativeSupervisor.Login(mode, false, enrolled, hasOwnerProfile, false, true, true) & NativeSupervisor.Desktop.Start) != 0;
#else
        mode == ReceiverMode.Registered || mode == ReceiverMode.Disabled && enrolled && !hasOwnerProfile;
#endif

    private bool StartDesktop(int session, string sid, bool registered)
    {
        bool launch = StartupEnabled(sid);
        if (launch)
        {
            using var image = ConsoleShareBroker.OpenInteractiveApplication(configuration.PublisherThumbprint);
            if (UpdateActive()) return false;
            InteractiveProcessLauncher.Start(session, sid, image.Name,
                !registered ? ["--machine-startup"] : NativeStandby.Installed ?
                    ["--startup", "--data-root", profile!.DesktopRoot, "--local-request"] :
                    ["--startup", "--data-root", profile!.DesktopRoot],
                SupportPlatformPaths.ProductDirectory);
        }
        else if (registered && workerIdentity?.SessionId != 0) StopWorker();
        desktopStarted = true;
        return launch;
    }

    internal static bool StartupAllowed(object? approval) =>
        approval == null || approval is byte[] bytes && bytes is [2 or 6, 0, 0, 0, ..];

    private static bool StartupEnabled(string sid)
    {
        const string link = "Remote Debugger.lnk";
        const string approval = @"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
        using var user = Registry.Users.OpenSubKey(sid) ?? throw new IOException("Windows profile is still loading.");
        using var status = user.OpenSubKey(approval);
        using var machine = Registry.LocalMachine.OpenSubKey(approval);
        return StartupAllowed(status?.GetValue(link)) && StartupAllowed(machine?.GetValue(link));
    }

    private void SyncTray(int session, string sid)
    {
        bool ready = session > 0 && workerIdentity != null && idleReceiver == workerIdentity;
        if (tray is { } current)
        {
            if (ready && current.Session == session && current.Sid == sid && !current.Running.IsCompleted) return;
            current.Stop.Cancel();
            current.Stop.Dispose();
            tray = null;
        }
        if (!ready || Environment.TickCount64 < nextTrayAttempt) return;
        nextTrayAttempt = Environment.TickCount64 + 5000;
        var stop = CancellationTokenSource.CreateLinkedTokenSource(lifetime);
        var token = stop.Token;
        tray = (session, sid, stop, Task.Run(() => ConsoleShareBroker.ShowReadyAsync(session, sid, configuration.PublisherThumbprint, SharingScope, token)));
    }

    private static bool DesktopIsAlive(VerifiedProcessIdentity? desktop)
    {
        if (desktop == null) return false;
        try
        {
            using var process = Process.GetProcessById(desktop.ProcessId);
            return !process.HasExited && process.StartTime.ToUniversalTime().Ticks == desktop.StartTicks;
        }
        catch (Exception ex) when (ex is ArgumentException or InvalidOperationException or System.ComponentModel.Win32Exception) { return false; }
    }

    private static void SecureStateDirectory()
    {
        _ = PrivilegedPathSafety.RequireUnderNonReparseRoot(UnattendedSupport.Root, SupportPlatformPaths.StateDirectory,
            includeLeaf: Directory.Exists(UnattendedSupport.Root));
        Directory.CreateDirectory(UnattendedSupport.Root);
        var acl = new DirectorySecurity();
        acl.SetAccessRuleProtection(true, false);
        foreach (var sid in new[] { WellKnownSidType.LocalSystemSid, WellKnownSidType.BuiltinAdministratorsSid })
            acl.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier(sid, null), FileSystemRights.FullControl,
                InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit, PropagationFlags.None, AccessControlType.Allow));
        new DirectoryInfo(UnattendedSupport.Root).SetAccessControl(acl);
    }

    private void StopWorker()
    {
        Volatile.Write(ref workerRestart, null);
        videoScope = null; // The enrollment identity can change only after stopping its owner.
        ClearVideoLease();
        DetachDesktop();
        serviceConsole = serviceConsole.WithRegisteredPipe(null);
        previousDesktop = null;
        ownerRelayConnected = false;
        if (worker == null) return;
        idleReceiver = null;
        SyncTray(0, "");
        try
        {
            Volatile.Write(ref stopping, 1);
            if (!worker.HasExited && !worker.WaitForExit(7000))
            {
                worker.Kill(entireProcessTree: true);
                if (!worker.WaitForExit(10000)) throw new TimeoutException("The signed-out agent did not release its listener.");
            }
        }
        catch (InvalidOperationException) { }
        worker.Dispose(); worker = null; workerIdentity = null;
        Volatile.Write(ref desktopTransport, null);
    }

    public void Dispose()
    {
        lock (sync) { disposed = 1; StopWorker(); }
    }
}
