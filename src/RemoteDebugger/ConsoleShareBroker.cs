using System.Diagnostics;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using PendingAction = RemoteDebugger.NativeShareState.PendingAction;
using PendingEvent = RemoteDebugger.NativeShareState.PendingEvent;
#endif

namespace RemoteDebugger;

internal sealed record ConsoleShareRequest(DesktopTransport Transport, bool AlreadyApproved, string? MachineScope);

internal sealed class ConsoleShareBroker
{
    internal const string Prefix = "RemoteDebugger.ConsoleShare.";
    private readonly object sync = new();
#if RD_NATIVE_DESKTOP
    private NativeShareState approval;
    private long Generation { get { lock (sync) return approval.Generation; } }
#else
    private (int Session, string Sid, string Controller)? approved;
    private int generation;
    private long Generation => Volatile.Read(ref generation);
#endif
    private VerifiedProcessIdentity? sharedDesktop;
    private sealed record Bootstrap(NamedPipeServerStream Pipe, Process Helper, long Started) : IDisposable
    {
        public void Dispose() { Pipe.Dispose(); Helper.Dispose(); }
    }

    private sealed record Pending(int Session, string Sid, CancellationTokenSource Stop)
    {
        internal Bootstrap? Ready;
    }
    private Pending? pending;

    internal static bool MatchesLockedConsole(int session, string? sid, (int Id, string? UserSid) console, bool? locked) =>
#if RD_NATIVE_DESKTOP
        NativeShareState.Pending(PendingEvent.BeforeLaunch, session, sid, console.Id, console.UserSid,
            locked: locked == true) == PendingAction.Start;
#else
        session > 0 && !string.IsNullOrEmpty(sid) && session == console.Id && sid == console.UserSid && locked == true;
#endif

    // Warm only the ordinary user process. No request, grant or sharing scope crosses the pipe here.
    internal void PrepareForUnlock(int session, string? userSid, string publisher, CancellationToken lifetime)
    {
        lock (sync)
        {
#if RD_NATIVE_DESKTOP
            var plan = NativeShareState.Pending(PendingEvent.Prepare, session, userSid, pending?.Session ?? 0,
                pending?.Sid, cancelled: lifetime.IsCancellationRequested);
            if (plan == PendingAction.Keep) return;
            DiscardPending();
            if (plan != PendingAction.Start || userSid == null || lifetime.IsCancellationRequested) return;
#else
            if (pending != null && pending.Session == session && pending.Sid == userSid && !lifetime.IsCancellationRequested) return;
            DiscardPending();
            if (session <= 0 || string.IsNullOrEmpty(userSid) || lifetime.IsCancellationRequested) return;
#endif
            var next = pending = new Pending(session, userSid, CancellationTokenSource.CreateLinkedTokenSource(lifetime));
            next.Stop.CancelAfter(TimeSpan.FromSeconds(20)); // Limit startup time while the service waits for the pipe.
            var ct = next.Stop.Token;
            _ = Task.Run(async () =>
            {
                try
                {
                    if (!MatchesLockedConsole(session, userSid, InteractiveProcessLauncher.ConsoleSession(),
                        InteractiveProcessLauncher.SessionLocked(session))) return;
                    Bootstrap helper;
                    using (var image = OpenInteractiveApplication(publisher, repair: false))
                        helper = await LaunchAsync(session, userSid, image.Name, ct);
                    lock (sync)
                    {
                        if (pending != next || ct.IsCancellationRequested) { helper.Dispose(); return; }
                        // ClearVideoLease cancels this preparation on loss of the watched console.
                        next.Stop.CancelAfter(Timeout.InfiniteTimeSpan);
                        next.Ready = helper;
                    }
                    await Task.Delay(Timeout.Infinite, ct);
                }
                catch (OperationCanceledException) when (ct.IsCancellationRequested) { }
                catch (Exception ex) { Trace.WriteLine("Desktop preparation stopped: " + ex.GetType().Name); }
                finally { lock (sync) { next.Ready?.Dispose(); next.Ready = null; } }
            });
        }
    }

    private void DiscardPending()
    {
        if (pending == null) return;
        pending.Stop.Cancel();
        pending.Stop.Dispose();
        pending = null;
    }

    private Bootstrap? TakeReady(int session, string sid, bool enabled)
    {
        lock (sync)
        {
            Bootstrap? result = null;
            if (pending is { Ready: { } ready } p &&
#if RD_NATIVE_DESKTOP
                NativeShareState.Pending(PendingEvent.Take, session, sid, p.Session, p.Sid,
                    cancelled: p.Stop.IsCancellationRequested, enabled: enabled) == PendingAction.Reuse &&
#else
                enabled && p.Session == session && p.Sid == sid && !p.Stop.IsCancellationRequested &&
#endif
                !ready.Helper.HasExited && ready.Pipe.IsConnected)
            {
                result = ready;
                p.Ready = null;
            }
            DiscardPending();
            return result;
        }
    }

    internal bool Reset()
    {
        lock (sync)
        {
#if RD_NATIVE_DESKTOP
            approval.Reset();
#else
            generation++;
            approved = null;
#endif
            sharedDesktop = null;
        }
        return true;
    }

    internal bool IsApproved(int session, string sid, string controller)
    {
#if RD_NATIVE_DESKTOP
        lock (sync) return approval.IsApproved(session, sid, controller);
#else
        lock (sync) return approved == (session, sid, controller);
#endif
    }

    internal VerifiedProcessIdentity? SharedDesktop { get { lock (sync) return sharedDesktop; } }

    internal void Remember(int session, string sid, string controller, long expectedGeneration, string? machineScope = null,
        VerifiedProcessIdentity? desktop = null)
    {
        lock (sync)
        {
#if RD_NATIVE_DESKTOP
            if (!approval.Remember(expectedGeneration, session, sid, controller, machineScope != null))
                throw new UnauthorizedAccessException("The Windows session changed.");
#else
            if (generation != expectedGeneration) throw new UnauthorizedAccessException("The Windows session changed.");
            // Turning a PC-wide choice off must not leave a cached personal approval behind.
            approved = machineScope == null ? (session, sid, controller) : null;
#endif
            sharedDesktop = desktop;
        }
    }

    // The idle window gets only an opaque settings identifier and a lifetime signal.
    internal static async Task ShowReadyAsync(int session, string sid, string publisher, string? scope, CancellationToken ct)
    {
        try
        {
            string name = Prefix + Guid.NewGuid().ToString("N");
            using var pipe = NamedPipeServerStreamAcl.Create(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
                PipeOptions.Asynchronous, 0, 0, SupportPipeSecurity.Create(sid));
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
            deadline.CancelAfter(TimeSpan.FromSeconds(20));
            using (var image = OpenInteractiveApplication(publisher))
            {
                if (ct.IsCancellationRequested || !InteractiveProcessLauncher.IsConsoleUnlocked(session, sid)) return;
                using var helper = Process.GetProcessById(InteractiveProcessLauncher.Start(session, sid, image.Name,
                    ["--presence-tray", name], Environment.SystemDirectory));
                await pipe.WaitForConnectionAsync(deadline.Token);
                if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid) || pid != helper.Id || helper.HasExited) return;
                await Wire.WriteAsync(pipe, scope ?? "", deadline.Token);
            }
            await pipe.ReadAsync(new byte[1], ct);
        }
        catch (Exception ex) { Trace.WriteLine("Receiver tray closed: " + ex.GetType().Name); }
    }

    internal async Task<DesktopTransport> PrepareAsync(VerifiedProcessIdentity caller, SupportConfiguration config, string controller, string? scope, CancellationToken ct)
    {
        if (!ProcessIdentity.IsLocalSystem(caller) || !AgentServer.ValidPrivateIdentity(controller) || string.IsNullOrEmpty(config.RegisteredUserSid) ||
            !string.Equals(config.RegisteredApplicationPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase))
            throw new UnauthorizedAccessException("Only the machine presence worker can request a desktop share.");
        long started = Generation;
        var (session, userSid) = InteractiveProcessLauncher.ConsoleSession();
        if (userSid == null || string.Equals(userSid, config.RegisteredUserSid, StringComparison.OrdinalIgnoreCase) ||
            !InteractiveProcessLauncher.IsConsoleUnlocked(session, userSid))
            throw new UnauthorizedAccessException("A different signed-in user must have the console unlocked.");

        ct.ThrowIfCancellationRequested();
        using var image = OpenInteractiveApplication(config.PublisherThumbprint);
        string application = image.Name;
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(20));
        deadline.Token.ThrowIfCancellationRequested();
        using var bootstrap = TakeReady(session, userSid, WindowsSharing.Enabled(scope)) ??
            await LaunchAsync(session, userSid, application, deadline.Token);
        var (pipe, helper, startTicks) = bootstrap;
        if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid) || pid != helper.Id || helper.HasExited)
            throw new UnauthorizedAccessException("Unexpected desktop share helper.");
        var desktop = ProcessIdentity.Capture(helper.Id);
        if (Generation != started || desktop.StartTicks != startTicks || desktop.SessionId != session || desktop.UserSid != userSid ||
            !string.Equals(desktop.ExecutablePath, application, StringComparison.OrdinalIgnoreCase) ||
            ProcessIdentity.Capture(caller.ProcessId) != caller || !InteractiveProcessLauncher.IsConsoleUnlocked(session, userSid))
            throw new UnauthorizedAccessException("The desktop share process or console changed.");

        string? machineScope = WindowsSharing.Enabled(scope) ? scope : null;
        var transport = new DesktopTransport("RemoteDebugger.Desktop." + Guid.NewGuid().ToString("N"),
            Convert.ToHexString(RandomNumberGenerator.GetBytes(32)), caller.ProcessId, desktop,
            UserTools: machineScope != null);
        await Wire.WriteAsync(pipe, new ConsoleShareRequest(transport, IsApproved(session, userSid, controller), machineScope), deadline.Token);
        if (!await Wire.ReadAsync<bool>(pipe, deadline.Token) || helper.HasExited ||
            !InteractiveProcessLauncher.IsConsoleUnlocked(session, userSid))
            throw new UnauthorizedAccessException("Screen sharing was not approved.");
        Remember(session, userSid, controller, started, machineScope, scope == null ? null : desktop);
        return transport;
    }

    private static async Task<Bootstrap> LaunchAsync(int session, string sid, string application, CancellationToken ct)
    {
        string name = Prefix + Guid.NewGuid().ToString("N");
        var pipe = NamedPipeServerStreamAcl.Create(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
            PipeOptions.Asynchronous, 0, 0, SupportPipeSecurity.Create(sid));
        Process? helper = null;
        try
        {
            ct.ThrowIfCancellationRequested();
            helper = Process.GetProcessById(InteractiveProcessLauncher.Start(session, sid, application,
                ["--share-desktop", name], Environment.SystemDirectory));
            long startTicks = helper.StartTime.ToUniversalTime().Ticks;
            await pipe.WaitForConnectionAsync(ct);
            return new(pipe, helper, startTicks);
        }
        catch { pipe.Dispose(); helper?.Dispose(); throw; }
    }

    internal static FileStream OpenInteractiveApplication(string publisher, bool repair = true)
    {
        string application = PrivilegedPathSafety.RequireUnderNonReparseRoot(SupportPlatformPaths.ApplicationExecutable,
            Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
        var image = File.OpenRead(application);
        try
        {
            var file = new FileInfo(application);
            var folder = file.Directory!;
            var directoryAcl = folder.GetAccessControl(AccessControlSections.Access);
            var fileAcl = file.GetAccessControl(AccessControlSections.Access);
            bool directoryChanged = AllowInteractiveLaunch(directoryAcl);
            bool fileChanged = AllowInteractiveLaunch(fileAcl);
            if (!repair && (directoryChanged || fileChanged)) throw new UnauthorizedAccessException("Interactive launch unavailable.");
            if (directoryChanged || fileChanged) AuthenticodeVerifier.VerifyPinnedTrusted(application, publisher);
            if (directoryChanged) folder.SetAccessControl(directoryAcl);
            if (fileChanged) file.SetAccessControl(fileAcl);
            return image;
        }
        catch { image.Dispose(); throw; }
    }

    internal static bool AllowInteractiveLaunch(FileSystemSecurity security)
    {
        var interactive = new SecurityIdentifier(WellKnownSidType.InteractiveSid, null);
        const FileSystemRights rights = FileSystemRights.ReadAndExecute;
        if (security.GetAccessRules(true, true, typeof(SecurityIdentifier)).OfType<FileSystemAccessRule>().Any(rule =>
            rule.IdentityReference.Equals(interactive) && rule.AccessControlType == AccessControlType.Allow &&
            !rule.PropagationFlags.HasFlag(PropagationFlags.InheritOnly) && (rule.FileSystemRights & rights) == rights)) return false;
        // This directory only. Never propagate application access to Support or Updater.
        security.AddAccessRule(new FileSystemAccessRule(interactive, rights, AccessControlType.Allow));
        return true;
    }
}
