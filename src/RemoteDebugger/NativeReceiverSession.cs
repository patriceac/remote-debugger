#if RD_NATIVE_DESKTOP
using System.Diagnostics;
using System.Runtime.InteropServices;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class NativeReceiverSession(Func<bool> updating, Action<bool>? activity)
{
    [StructLayout(LayoutKind.Sequential)]
    private struct State
    {
        internal long Seen, Lost, LostUtc, Restart, Started;
        internal Flags Flags;
        internal uint Reserved;
    }
    [Flags] private enum Flags : uint { Paired = 1, Matched = 2, Mobile = 4, Ended = 8, Lost = 16, Expired = 32 }
    private enum Event { Snapshot, Pair, Observe, Match, AwaitRestart, CompleteRestart, Disconnect, End, Reset }
    private delegate int Advance(ref State state, Event action, long now, long utc, long value, Flags flags, out long deadline);
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_receiver_session");
    internal enum ActionRequired { None, PauseInput, ReleaseUpdate, Terminate }
    private delegate ActionRequired Poll(ref State state, long now, long utc, int facts);
    private static readonly Poll Watch = NativeFrames.Export<Poll>("rd_receiver_watch");
    private readonly object sync = new();
    private State state;

    private Flags Read(out long deadline) => (Flags)Step(ref state, Event.Snapshot,
        Stopwatch.GetElapsedTime(0).Ticks, DateTimeOffset.UtcNow.UtcTicks, 0, 0, out deadline);

    private void Apply(Event action, long value = 0, Flags flags = 0)
    {
        lock (sync)
        {
            if (Step(ref state, action, Stopwatch.GetElapsedTime(0).Ticks, DateTimeOffset.UtcNow.UtcTicks,
                value, flags, out _) < 0)
                throw new InvalidOperationException("Restart recovery requires a live session and a deadline within one hour.");
            if (action is Event.Pair or Event.End or Event.Reset) activity?.Invoke(action == Event.Pair);
        }
    }

    internal void Pair(bool binaryMatched, DateTimeOffset? existingStart = null, bool mobileController = false) =>
        Apply(Event.Pair, existingStart?.UtcTicks ?? 0, (binaryMatched ? Flags.Matched : 0) | (mobileController ? Flags.Mobile : 0));
    internal void Observe() => Apply(Event.Observe);
    internal void SetBinaryMatched(bool value) => Apply(Event.Match, flags: value ? Flags.Matched : 0);
    internal void AwaitRestart(DateTimeOffset deadline) => Apply(Event.AwaitRestart, deadline.UtcTicks);
    internal void CompleteRestart() => Apply(Event.CompleteRestart);
    internal void Disconnect() => Apply(Event.Disconnect);
    internal void End() => Apply(Event.End);
    internal void ResetForPairing() => Apply(Event.Reset);

    internal ActionRequired Check(bool switching, bool standaloneScreen, bool releaseUpdate)
    {
        lock (sync) return Watch(ref state, Stopwatch.GetElapsedTime(0).Ticks, DateTimeOffset.UtcNow.UtcTicks,
            (switching ? 1 : 0) | (standaloneScreen ? 2 : 0) | (releaseUpdate ? 4 : 0));
    }

    internal bool TryEnd(SupportSessionSnapshot? expected)
    {
        lock (sync)
        {
            if (expected != null && (!expected.HasPaired || expected != Snapshot)) return false;
            End();
            return true;
        }
    }

    internal bool ShouldExit { get { lock (sync) return (Read(out _) & (Flags.Ended | Flags.Expired)) != 0; } }
    internal SupportSessionSnapshot Snapshot
    {
        get
        {
            lock (sync)
            {
                var flags = Read(out long deadline);
                bool paired = flags.HasFlag(Flags.Paired);
                bool connected = paired && (flags & (Flags.Ended | Flags.Lost)) == 0;
                string status = (flags & (Flags.Ended | Flags.Expired)) != 0 ? "ended" : !paired ? "pairing"
                    : !connected ? "reconnecting" : updating() ? "updating" : "connected";
                return new(connected, paired, Utc(deadline), status, flags.HasFlag(Flags.Matched), Utc(state.Started))
                    { MobileController = flags.HasFlag(Flags.Mobile) };
            }
        }
    }

    private static DateTimeOffset? Utc(long ticks) => ticks == 0 ? null : new DateTimeOffset(ticks, TimeSpan.Zero);
}
#endif
