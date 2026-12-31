namespace RemoteDebugger.Core;

public sealed record SupportSessionSnapshot(bool Connected, bool HasPaired, DateTimeOffset? DisconnectDeadlineUtc,
    string State, bool BinaryMatched, DateTimeOffset? StartedUtc)
{
    public bool MobileController { get; init; }
    public bool Ready => Connected && State == "connected";
}

/// <summary>One logical session across many RPC sockets and rolling screen streams.</summary>
#if RD_NATIVE_DESKTOP
public static class SupportSession
#else
public sealed class SupportSession(TimeProvider? clock = null, Func<bool>? updating = null, Action<bool>? activity = null)
#endif
{
    public static readonly TimeSpan HeartbeatInterval = TimeSpan.FromSeconds(5);
    public static readonly TimeSpan HeartbeatTimeout = TimeSpan.FromSeconds(15);
    public static readonly TimeSpan DisconnectGrace = TimeSpan.FromMinutes(10);
#if !RD_NATIVE_DESKTOP
    private readonly TimeProvider time = clock ?? TimeProvider.System;
    private readonly object sync = new();
    private bool paired, matched, mobile, ended;
    private long lastSeen;
    private long? disconnected;
    private DateTimeOffset? startedUtc, disconnectUtc;
    private DateTimeOffset? restartDeadline;
    public void Pair(bool binaryMatched, DateTimeOffset? existingStart = null, bool mobileController = false)
    {
        lock (sync) { paired = true; ended = false; matched = binaryMatched; mobile = mobileController; lastSeen = time.GetTimestamp(); disconnected = null; disconnectUtc = null; restartDeadline = null; startedUtc = existingStart ?? time.GetUtcNow(); activity?.Invoke(true); }
    }
    public void Observe()
    {
        lock (sync) { if (!paired || ended || IsExpired()) return; lastSeen = time.GetTimestamp(); disconnected = null; disconnectUtc = null; }
    }
    public void SetBinaryMatched(bool value) { lock (sync) matched = value; }
    public void AwaitRestart(DateTimeOffset deadline)
    {
        lock (sync)
        {
            if (!paired || ended || deadline <= time.GetUtcNow() || deadline > time.GetUtcNow().AddHours(1))
                throw new InvalidOperationException("Restart recovery requires a live session and a deadline within one hour.");
            restartDeadline = deadline;
        }
    }
    public void CompleteRestart() { lock (sync) { restartDeadline = null; lastSeen = time.GetTimestamp(); disconnected = null; disconnectUtc = null; } }
    public void Disconnect()
    {
        lock (sync) { if (paired && !ended && disconnected == null) { disconnected = time.GetTimestamp(); disconnectUtc = time.GetUtcNow(); } }
    }
    public void End() => TryEnd(null);
    public bool TryEnd(SupportSessionSnapshot? expected)
    {
        lock (sync)
        {
            // Observe() can restore a disconnected session while a local command is in flight.
            if (expected != null && (!expected.HasPaired || expected != Snapshot)) return false;
            ended = true; paired = false; matched = false; mobile = false;
            activity?.Invoke(false);
            return true;
        }
    }
    public void ResetForPairing()
    {
        lock (sync) { paired = false; matched = false; mobile = false; ended = false; disconnected = null; disconnectUtc = null; startedUtc = null; restartDeadline = null; activity?.Invoke(false); }
    }
    private void DetectDisconnect()
    {
        if (paired && !ended && disconnected == null && time.GetElapsedTime(lastSeen) >= HeartbeatTimeout)
        {
            // Base the deadline on the first missed heartbeat, even if the UI thread
            // or scheduler did not run for a while.
            disconnected = lastSeen + (long)(HeartbeatTimeout.TotalSeconds * time.TimestampFrequency);
            disconnectUtc = time.GetUtcNow() - time.GetElapsedTime(disconnected.Value);
        }
    }
    private bool IsExpired() { DetectDisconnect(); return restartDeadline is { } deadline ? time.GetUtcNow() >= deadline : disconnected != null && time.GetElapsedTime(disconnected.Value) >= DisconnectGrace; }
    public bool ShouldExit { get { lock (sync) return ended || IsExpired(); } }
    public SupportSessionSnapshot Snapshot
    {
        get
        {
            lock (sync)
            {
                DetectDisconnect(); bool expired = IsExpired(); bool connected = paired && !ended && disconnected == null;
                string state = ended || expired ? "ended" : !paired ? "pairing" : !connected ? "reconnecting" : updating?.Invoke() == true ? "updating" : "connected";
                return new(connected, paired, restartDeadline ?? disconnectUtc + DisconnectGrace, state, matched, startedUtc) { MobileController = mobile };
            }
        }
    }
#endif
}
