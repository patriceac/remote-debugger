using System.Diagnostics;
#if !RD_NATIVE_DESKTOP
using System.Security.AccessControl;
using System.Security.Principal;
using RemoteDebugger.Core;
#endif

namespace RemoteDebugger;

// Broker only. The signed, fixed Remote Debugger worker receives the original
// interactive token. No application paths, arguments or exit text cross back.
internal static class SoftwareDelivery
{
#if !RD_NATIVE_DESKTOP
    internal static bool Active => Volatile.Read(ref active) != 0;
    private static int active;
    internal static async Task ListenAsync(SupportConfiguration config, CancellationToken ct)
    {
        SoftwarePresence? last = null;
        while (!ct.IsCancellationRequested)
        {
            try
            {
                if (File.Exists(WindowsFeed.Enrolled) && !File.Exists(WindowsFeed.Pending) && !UpdateTrial.IsPending)
                {
                    PrivilegedPathSafety.RequireUnderNonReparseRoot(WindowsFeed.Data, Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
                    var target = File.ReadAllText(WindowsFeed.Enrolled);
                    var (session, sid) = InteractiveProcessLauncher.ConsoleSession();
                    string account = sid == null ? "" : MaintenanceOrder.UserId(target, sid);
                    if (!NativeStandby.Installed && (last == null || account != last.Account || last.Seen < DateTimeOffset.UtcNow.AddMinutes(-2)))
                    {
                        string name = sid == null ? "" : new SecurityIdentifier(sid).Translate(typeof(NTAccount)).Value;
                        var presence = new SoftwarePresence(account, name, DateTimeOffset.UtcNow);
                        UpdateTrial.Write(SoftwareMailbox.Presence, presence);
                        last = presence;
                    }

                    if (sid != null && SoftwareMailbox.Read<SoftwareTicket>(SoftwareMailbox.Request) is { } ticket &&
                        ticket.Order.Account == account && ticket.Until > DateTimeOffset.UtcNow &&
                        SoftwareMailbox.Read<SoftwareResult>(SoftwareMailbox.Result)?.Answers(ticket) != true &&
                        InteractiveProcessLauncher.IsConsoleUnlocked(session, sid))
                    {
                        SoftwareMailbox.Verify(ticket, target, sid, DateTimeOffset.UtcNow);
                        Volatile.Write(ref active, 1);
                        bool install = ticket.Phase == "install";
                        using var guard = install ? SupportPlatformPaths.AcquireUpdateLock() : null;
                        // Never re-run a third-party installer with an unknown exit
                        // after service loss. Solitaire can verify its own selection.
                        bool interrupted = install && ticket.Order.PackageId != MaintenanceOrder.Solitaire &&
                            SoftwareMailbox.Read<SoftwareTicket>(SoftwareMailbox.Installing)?.Order.Id == ticket.Order.Id;
                        if (install) UpdateTrial.Write(SoftwareMailbox.Installing, ticket);
                        var result = interrupted ? SoftwareExit.Interrupted : await DeliverAsync(config, ticket, session, sid, ct);
                        UpdateTrial.Write(SoftwareMailbox.Result, new SoftwareResult(ticket.Order.Id, ticket.Phase,
                            result, DateTimeOffset.UtcNow, ticket.Until));
                        if (install) File.Delete(SoftwareMailbox.Installing);
                    }
                }
            }
            catch (OperationCanceledException) when (ct.IsCancellationRequested) { break; }
            catch (Exception ex) { Trace.WriteLine("Software dispatch deferred: " + ex.GetType().Name); }
            finally { Volatile.Write(ref active, 0); }
            await Task.Delay(TimeSpan.FromSeconds(5), ct).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        }
    }

    private static async Task<SoftwareExit> DeliverAsync(SupportConfiguration config, SoftwareTicket ticket,
        int session, string sid, CancellationToken ct)
    {
        string path = PrivilegedPathSafety.RequireUnderNonReparseRoot(SoftwareMailbox.Ticket,
            Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
        // Prepare in the SYSTEM-only directory and publish with read access to just this SID.
        string temp = Path.Combine(WindowsFeed.Data, "dispatch.json");
        UpdateTrial.Write(temp, ticket);
        var acl = new FileSecurity();
        acl.SetAccessRuleProtection(true, false);
        foreach (var owner in new[] { WellKnownSidType.LocalSystemSid, WellKnownSidType.BuiltinAdministratorsSid })
            acl.AddAccessRule(new(new SecurityIdentifier(owner, null), FileSystemRights.FullControl, AccessControlType.Allow));
        acl.AddAccessRule(new(new SecurityIdentifier(sid), FileSystemRights.Read, AccessControlType.Allow));
        new FileInfo(temp).SetAccessControl(acl);
        UpdateTrial.Replace(temp, path);
        try { return await RunWorkerAsync(config, ticket.Order.Id, session, sid, ct); }
        finally { File.Delete(path); }
    }
#endif

    internal static async Task<SoftwareExit> RunWorkerAsync(SupportConfiguration config, string orderId,
        int session, string sid, CancellationToken ct)
    {
        using var image = ConsoleShareBroker.OpenInteractiveApplication(config.PublisherThumbprint);
        var known = InstalledImages.Match(image, InstalledImages.RecordPath, SupportPlatformPaths.ApplicationExecutable,
            SupportPlatformPaths.ServiceExecutable);
        if (known?.Publisher != config.PublisherThumbprint)
        {
            AuthenticodeVerifier.VerifyPinnedTrusted(image.Name, config.PublisherThumbprint);
            if (FileVersionInfo.GetVersionInfo(image.Name) is not { ProductName: "RemoteDebugger", OriginalFilename: "RemoteDebugger.dll" })
                return SoftwareExit.InvalidPackage;
        }
        if (!InteractiveProcessLauncher.IsConsoleUnlocked(session, sid)) return SoftwareExit.NoUser;
        ct.ThrowIfCancellationRequested();
        int id;
        try
        {
            id = InteractiveProcessLauncher.Start(session, sid, image.Name,
                ["--user-software", orderId], SupportPlatformPaths.ProductDirectory);
        }
        catch (UnauthorizedAccessException) { return SoftwareExit.Elevated; }
        using var worker = Process.GetProcessById(id);
        try { await worker.WaitForExitAsync(ct).WaitAsync(TimeSpan.FromMinutes(15), ct); }
        catch (TimeoutException) { return SoftwareExit.Interrupted; }
        return Enum.IsDefined((SoftwareExit)worker.ExitCode) ? (SoftwareExit)worker.ExitCode : SoftwareExit.Failed;
    }
}
