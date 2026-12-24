using System.Diagnostics;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record ConsoleShareRequest(DesktopTransport Transport, bool AlreadyApproved);

internal sealed class ConsoleShareBroker
{
    internal const string Prefix = "RemoteDebugger.ConsoleShare.";
    private readonly object sync = new();
    private (int Session, string Sid, string Controller)? approved;
    private int generation;

    internal bool Reset()
    {
        lock (sync) { generation++; approved = null; }
        return true;
    }

    internal bool IsApproved(int session, string sid, string controller)
    {
        lock (sync) return approved == (session, sid, controller);
    }

    internal void Remember(int session, string sid, string controller, int expectedGeneration)
    {
        lock (sync)
        {
            if (generation != expectedGeneration) throw new UnauthorizedAccessException("The Windows session changed.");
            approved = (session, sid, controller);
        }
    }

    // This pipe only signals the lifetime of the idle tray. No sharing request
    // or desktop transport is ever sent to the status process.
    internal static async Task ShowReadyAsync(int session, string sid, string publisher, CancellationToken ct)
    {
        try
        {
            string name = Prefix + Guid.NewGuid().ToString("N");
            using var pipe = NamedPipeServerStreamAcl.Create(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
                PipeOptions.Asynchronous, 0, 0, SupportPipeSecurity.Create(sid));
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
            deadline.CancelAfter(TimeSpan.FromSeconds(20));
            string application = PrivilegedPathSafety.RequireUnderNonReparseRoot(SupportPlatformPaths.ApplicationExecutable,
                Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
            using (File.OpenRead(application))
            {
                EnsureInteractiveExecute(application, publisher);
                if (ct.IsCancellationRequested || !InteractiveProcessLauncher.IsConsoleUnlocked(session, sid)) return;
                using var helper = Process.GetProcessById(InteractiveProcessLauncher.Start(session, sid, application,
                    ["--presence-tray", name], Environment.SystemDirectory));
                await pipe.WaitForConnectionAsync(deadline.Token);
                if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid) || pid != helper.Id || helper.HasExited) return;
            }
            await pipe.ReadAsync(new byte[1], ct);
        }
        catch (Exception ex) { Trace.WriteLine("Receiver tray closed: " + ex.GetType().Name); }
    }

    internal async Task<DesktopTransport> PrepareAsync(VerifiedProcessIdentity caller, SupportConfiguration config, string controller, CancellationToken ct)
    {
        if (!ProcessIdentity.IsLocalSystem(caller) || !AgentServer.ValidPrivateIdentity(controller) || string.IsNullOrEmpty(config.RegisteredUserSid) ||
            !string.Equals(config.RegisteredApplicationPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase))
            throw new UnauthorizedAccessException("Only the machine presence worker can request a desktop share.");
        int started = Volatile.Read(ref generation);
        var (session, userSid) = InteractiveProcessLauncher.ConsoleSession();
        if (userSid == null || string.Equals(userSid, config.RegisteredUserSid, StringComparison.OrdinalIgnoreCase) ||
            !InteractiveProcessLauncher.IsConsoleUnlocked(session, userSid))
            throw new UnauthorizedAccessException("A different signed-in user must have the console unlocked.");

        ct.ThrowIfCancellationRequested();
        string application = PrivilegedPathSafety.RequireUnderNonReparseRoot(SupportPlatformPaths.ApplicationExecutable,
            Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
        using var image = File.OpenRead(application);
        EnsureInteractiveExecute(application, config.PublisherThumbprint);
        string name = Prefix + Guid.NewGuid().ToString("N");
        using var pipe = NamedPipeServerStreamAcl.Create(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
            PipeOptions.Asynchronous, 0, 0, SupportPipeSecurity.Create(userSid));
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(20));
        deadline.Token.ThrowIfCancellationRequested();
        using var helper = Process.GetProcessById(InteractiveProcessLauncher.Start(session, userSid, application,
            ["--share-desktop", name], Environment.SystemDirectory));
        long startTicks = helper.StartTime.ToUniversalTime().Ticks;
        await pipe.WaitForConnectionAsync(deadline.Token);
        if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid) || pid != helper.Id || helper.HasExited)
            throw new UnauthorizedAccessException("Unexpected desktop share helper.");
        var desktop = ProcessIdentity.Capture(helper.Id);
        if (desktop.StartTicks != startTicks || desktop.SessionId != session || desktop.UserSid != userSid ||
            !string.Equals(desktop.ExecutablePath, application, StringComparison.OrdinalIgnoreCase) ||
            ProcessIdentity.Capture(caller.ProcessId) != caller || !InteractiveProcessLauncher.IsConsoleUnlocked(session, userSid))
            throw new UnauthorizedAccessException("The desktop share process or console changed.");

        var transport = new DesktopTransport("RemoteDebugger.Desktop." + Guid.NewGuid().ToString("N"),
            Convert.ToHexString(RandomNumberGenerator.GetBytes(32)), caller.ProcessId, desktop);
        await Wire.WriteAsync(pipe, new ConsoleShareRequest(transport, IsApproved(session, userSid, controller)), deadline.Token);
        if (!await Wire.ReadAsync<bool>(pipe, deadline.Token) || helper.HasExited ||
            !InteractiveProcessLauncher.IsConsoleUnlocked(session, userSid))
            throw new UnauthorizedAccessException("Screen sharing was not approved.");
        Remember(session, userSid, controller, started);
        return transport;
    }

    private static void EnsureInteractiveExecute(string application, string publisher)
    {
        var file = new FileInfo(application);
        var security = file.GetAccessControl(AccessControlSections.Access);
        var interactive = new SecurityIdentifier(WellKnownSidType.InteractiveSid, null);
        const FileSystemRights rights = FileSystemRights.ReadAndExecute;
        if (security.GetAccessRules(true, true, typeof(SecurityIdentifier)).OfType<FileSystemAccessRule>().Any(rule =>
            rule.IdentityReference.Equals(interactive) && rule.AccessControlType == AccessControlType.Allow &&
            (rule.FileSystemRights & rights) == rights)) return;

        AuthenticodeVerifier.VerifyPinnedTrusted(application, publisher);
        security.AddAccessRule(new FileSystemAccessRule(interactive, rights, AccessControlType.Allow));
        file.SetAccessControl(security);
    }
}
