#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class NativeReceiverSession(Func<bool> updating, Action<bool>? activity, TimeProvider? clock = null)
{
    [StructLayout(LayoutKind.Sequential)]
    private struct State
    {
        internal long Seen, Lost, LostUtc, Restart, Started;
        internal Flags Flags;
        internal uint Reserved;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct View
    {
        internal long Started, Deadline;
        internal Flags Flags;
        internal int Phase;
    }
    private static readonly string[] Phases = ["pairing", "connected", "reconnecting", "updating", "ended"];
    [Flags] private enum Flags : uint { Paired = 1, Matched = 2, Mobile = 4, Connected = 32, Updating = 64 }
    private enum Event { Snapshot, Pair, Observe, Match, AwaitRestart, CompleteRestart, Disconnect, End, Reset, TryEnd, Wan }
    private delegate int Advance(ref State state, Event action, long now, long utc, long value, Flags flags, ref View view);
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_receiver_session");
    internal enum ActionRequired { None, PauseInput, ReleaseUpdate, Terminate }
    private delegate ActionRequired Poll(ref State state, long now, long utc, int facts);
    private static readonly Poll Watch = NativeFrames.Export<Poll>("rd_receiver_watch");
    private readonly TimeProvider time = clock ?? TimeProvider.System;
    private readonly object sync = new();
    private State state;

    private int AdvanceSession(Event action, ref View view, long value = 0, Flags flags = 0) =>
        Step(ref state, action, time.GetElapsedTime(0).Ticks, time.GetUtcNow().UtcTicks, value, flags, ref view);

    private Flags UpdateStatus => state.Flags.HasFlag(Flags.Paired) && updating() ? Flags.Updating : 0;

    private void Apply(Event action, long value = 0, Flags flags = 0)
    {
        lock (sync)
        {
            View view = default;
            if (AdvanceSession(action, ref view, value, flags) < 0)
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
        lock (sync) return Watch(ref state, time.GetElapsedTime(0).Ticks, time.GetUtcNow().UtcTicks,
            (switching ? 1 : 0) | (standaloneScreen ? 2 : 0) | (releaseUpdate ? 4 : 0));
    }

    internal (bool Configure, bool Stop) Wan(bool active, bool enabled)
    {
        lock (sync)
        {
            View view = default;
            int plan = AdvanceSession(Event.Wan, ref view, flags: (Flags)((active ? 1 : 0) | (enabled ? 2 : 0)));
            return ((plan & 1) != 0, (plan & 2) != 0);
        }
    }

    internal bool TryEnd(SupportSessionSnapshot? expected)
    {
        if (expected == null) { End(); return true; }
        View view = new()
        {
            Started = expected.StartedUtc?.UtcTicks ?? 0,
            Deadline = expected.DisconnectDeadlineUtc?.UtcTicks ?? 0,
            Phase = Array.IndexOf(Phases, expected.State),
            Flags = (expected.Connected ? Flags.Connected : 0) | (expected.HasPaired ? Flags.Paired : 0) |
                (expected.BinaryMatched ? Flags.Matched : 0) | (expected.MobileController ? Flags.Mobile : 0)
        };
        lock (sync)
        {
            if (AdvanceSession(Event.TryEnd, ref view, flags: UpdateStatus) != 1) return false;
            activity?.Invoke(false);
            return true;
        }
    }

    internal bool ShouldExit
    {
        get { lock (sync) { View view = default; return AdvanceSession(Event.Snapshot, ref view) == 1; } }
    }
    internal SupportSessionSnapshot Snapshot
    {
        get
        {
            lock (sync)
            {
                View view = default;
                AdvanceSession(Event.Snapshot, ref view, flags: UpdateStatus);
                return new(view.Flags.HasFlag(Flags.Connected), view.Flags.HasFlag(Flags.Paired), Utc(view.Deadline),
                    Phases[view.Phase], view.Flags.HasFlag(Flags.Matched), Utc(view.Started))
                    { MobileController = view.Flags.HasFlag(Flags.Mobile) };
            }
        }
    }

    private static DateTimeOffset? Utc(long ticks) => ticks == 0 ? null : new DateTimeOffset(ticks, TimeSpan.Zero);
}
#endif
