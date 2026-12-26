namespace RemoteDebugger;

internal sealed class DirectUpdateSchedule(DateTimeOffset started)
{
    internal static readonly TimeSpan RetryInterval = WindowsFeed.CheckInterval;
    private HashSet<string> pending = new(StringComparer.OrdinalIgnoreCase);
    private HashSet<string> online = new(StringComparer.OrdinalIgnoreCase);
    internal DateTimeOffset? DueUtc { get; private set; }

    internal void Refresh(IEnumerable<string> keys, DateTimeOffset now, IEnumerable<string>? reachable = null)
    {
        var next = keys.ToHashSet(StringComparer.OrdinalIgnoreCase);
        var visible = (reachable ?? []).ToHashSet(StringComparer.OrdinalIgnoreCase);
        // An offline legacy PC can miss every 12-hour check. Retry when discovery sees it return.
        if (next.Count == 0) DueUtc = null;
        else if (DueUtc == null || next.Any(key => !pending.Contains(key) || visible.Contains(key) && !online.Contains(key)))
            DueUtc = now + WindowsFeed.StartupDelay(now - started);
        pending = next;
        online = visible;
    }

    internal void Defer(DateTimeOffset now) => DueUtc = pending.Count == 0 ? null : now + RetryInterval;
}
