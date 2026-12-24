using System.Diagnostics;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class ConsoleShareBroker
{
    internal const string Prefix = "RemoteDebugger.ConsoleShare.";

    internal static async Task<DesktopTransport> PrepareAsync(VerifiedProcessIdentity caller, SupportConfiguration config, CancellationToken ct)
    {
        if (!ProcessIdentity.IsLocalSystem(caller) || string.IsNullOrEmpty(config.RegisteredUserSid) ||
            !string.Equals(config.RegisteredApplicationPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase))
            throw new UnauthorizedAccessException("Only the machine presence worker can request a desktop share.");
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
        deadline.CancelAfter(TimeSpan.FromSeconds(15));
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
        await Wire.WriteAsync(pipe, transport, deadline.Token);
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
