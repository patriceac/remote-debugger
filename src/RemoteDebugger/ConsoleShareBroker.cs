using System.Diagnostics;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record ConsoleShareRequest(DesktopTransport Transport, bool AlreadyApproved, string? MachineScope);

internal sealed class ConsoleShareBroker
{
    internal const string Prefix = "RemoteDebugger.ConsoleShare.";
    private readonly object sync = new();
    private (int Session, string Sid, string Controller)? approved;
    private VerifiedProcessIdentity? sharedDesktop;
    private int generation;

    internal bool Reset()
    {
        lock (sync) { generation++; approved = null; sharedDesktop = null; }
        return true;
    }

    internal bool IsApproved(int session, string sid, string controller)
    {
        lock (sync) return approved == (session, sid, controller);
    }

    internal VerifiedProcessIdentity? SharedDesktop { get { lock (sync) return sharedDesktop; } }

    internal void Remember(int session, string sid, string controller, int expectedGeneration, string? machineScope = null,
        VerifiedProcessIdentity? desktop = null)
    {
        lock (sync)
        {
            if (generation != expectedGeneration) throw new UnauthorizedAccessException("The Windows session changed.");
            // Turning a PC-wide choice off must not leave a cached personal approval behind.
            approved = machineScope == null ? (session, sid, controller) : null;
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
        int started = Volatile.Read(ref generation);
        var (session, userSid) = InteractiveProcessLauncher.ConsoleSession();
        if (userSid == null || string.Equals(userSid, config.RegisteredUserSid, StringComparison.OrdinalIgnoreCase) ||
            !InteractiveProcessLauncher.IsConsoleUnlocked(session, userSid))
            throw new UnauthorizedAccessException("A different signed-in user must have the console unlocked.");

        ct.ThrowIfCancellationRequested();
        using var image = OpenInteractiveApplication(config.PublisherThumbprint);
        string application = image.Name;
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
        string? machineScope = WindowsSharing.Enabled(scope) ? scope : null;
        await Wire.WriteAsync(pipe, new ConsoleShareRequest(transport, IsApproved(session, userSid, controller), machineScope), deadline.Token);
        if (!await Wire.ReadAsync<bool>(pipe, deadline.Token) || helper.HasExited ||
            !InteractiveProcessLauncher.IsConsoleUnlocked(session, userSid))
            throw new UnauthorizedAccessException("Screen sharing was not approved.");
        Remember(session, userSid, controller, started, machineScope, scope == null ? null : desktop);
        return transport;
    }

    internal static FileStream OpenInteractiveApplication(string publisher)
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
