using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Only SYSTEM can write the mailbox. The updater never opens any per-user path,
// downloads application bytes, or starts an application installer.
internal sealed record SoftwareTicket(MaintenanceOrder Order, string Phase, DateTimeOffset Until);
#if !RD_NATIVE_DESKTOP
internal sealed record SoftwarePresence(string Account, string AccountName, DateTimeOffset Seen);
internal sealed record SoftwareResult(string Id, string Phase, SoftwareExit Exit, DateTimeOffset At, DateTimeOffset Until)
{
    // A long download or setup can finish after the poller renewed its delivery
    // window. Its completion also answers a renewal made while it was running.
    internal bool Answers(SoftwareTicket request) => request.Order.Id == Id && request.Phase == Phase &&
        (Until == request.Until || At >= request.Until - SoftwareMailbox.Lease);
}
#endif
internal enum SoftwareExit
{
    Prepared = 20, PendingActivation, Installed, Retry, NoUser, Elevated, InvalidPackage,
    Failed, Superseded, LauncherPending, StorageFailure, Reverted, InUse, Interrupted
}

internal static class SoftwareMailbox
{
#if !RD_NATIVE_DESKTOP
    internal static readonly TimeSpan Lease = TimeSpan.FromSeconds(90);
    internal static string Installing => Path.Combine(WindowsFeed.Data, "software-installing.json");
    internal static string Presence => Path.Combine(WindowsFeed.Data, "console.json");
    internal static string Request => Path.Combine(WindowsFeed.Data, "software-request.json");
    internal static string Result => Path.Combine(WindowsFeed.Data, "software-result.json");
#endif
    internal static string Ticket => Path.Combine(WindowsFeed.Install, "software-ticket.json");
    private static readonly JsonSerializerOptions Options = new(JsonSerializerDefaults.Web);
    internal static T? Read<T>(string path) where T : class
    {
        if (!File.Exists(path)) return null;
        using var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete);
        if (file.Length > 8192) throw new InvalidDataException("Invalid software mailbox record.");
        return JsonSerializer.Deserialize<T>(file, Options);
    }

    internal static void Verify(SoftwareTicket ticket, string target, string sid, DateTimeOffset now)
    {
        var order = ticket.Order;
        order.Verify(target, now);
        if (!order.IsSoftware || order.Account != MaintenanceOrder.UserId(target, sid) ||
            ticket.Phase is not ("prepare" or "install" or "inspect") ||
            ticket.Until <= now || ticket.Until > now.AddMinutes(2))
            throw new UnauthorizedAccessException("Software order does not belong to this session.");
    }
}
