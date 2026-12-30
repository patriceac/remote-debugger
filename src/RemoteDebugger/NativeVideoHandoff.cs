#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// One receiver stream owns this state across login changes. The host retains
// cancellation, attested pipe handles, the ACK stream and actual Windows checks.
[StructLayout(LayoutKind.Sequential)]
internal struct NativeVideoHandoff
{
    private long lost, idleAt, lastSample;
    private int session, fromSignIn, started, progress;
    internal readonly long? LostAt => lost > 0 ? lost : null;
    internal readonly int LostSession => session;
    internal readonly bool FromSignIn => fromSignIn != 0;
    internal readonly bool Started => started != 0;

    private enum Event { Open, Loss, Preview, Sent, Gap }
    private enum Rule { Change, Source, Ending, Fresh, Desktop, Rebind, Retire }
    private delegate int Advance(ref NativeVideoHandoff state, Event action, long now, long tick, int flags);
    private delegate int Check(Rule rule, long a, long b, long c, long d, int flags);
    private static readonly Advance Move = NativeFrames.Export<Advance>("rd_video_handoff");
    private static readonly Check Allow = NativeFrames.Export<Check>("rd_video_window");

    internal enum Preview { Reject = -1, Continue, Live, SigningOut, Welcome }
    internal enum Negotiation { Failed = -2, Retry, Geometry, First }
    internal readonly record struct Wait(int Value)
    {
        internal int Delay => Value & 255;
        internal bool Switching => (Value & 256) != 0;
        internal bool Idle => (Value & 512) != 0;
        internal bool Retiring => (Value & 1024) != 0;
    }

    internal Negotiation Open(bool ok, string? error, bool streamStarted) =>
        (Negotiation)Move(ref this, Event.Open, 0, 0, (ok ? 1 : 0) |
            (error is "session_changed" or "stream_failed" ? 2 : 0) | (streamStarted ? 4 : 0));
    internal void Lost(int id, bool signIn) => Move(ref this, Event.Loss, Environment.TickCount64, id, signIn ? 1 : 0);
    internal Preview BeginPreview(bool replacement, bool ending) =>
        (Preview)Move(ref this, Event.Preview, 0, 0, (replacement ? 1 : 0) | (ending ? 2 : 0));
    internal void Sent(long now) => Move(ref this, Event.Sent, now, 0, 0);
    internal Wait Gap(long tick, bool pulled, bool shared) =>
        new(Move(ref this, Event.Gap, Environment.TickCount64, tick, (pulled ? 1 : 0) | (shared ? 2 : 0)));

    internal static bool Matches(WindowsConsoleChange? change, int session, bool fromSignIn, long lostAt, long now) =>
        lostAt > 0 && change != null && change.IsFresh(now) &&
        Allow(Rule.Change, session, change.SessionId, change.At - lostAt, now - lostAt, change.SignedOut != fromSignIn ? 1 : 0) == 1;
    internal static bool Source(WindowsConsoleChange? change, int lost, int active, bool signedOut) =>
        change != null && Allow(Rule.Source, lost, active, change.SessionId, 0, change.SignedOut && signedOut ? 1 : 0) == 1;
    internal static bool Ending(int lostSession, int session, long lost, long now, long deadline, bool ending) =>
        lost > 0 && now >= lost && Allow(Rule.Ending, lostSession, session, now - lost, now < deadline ? 1 : 0, ending ? 1 : 0) == 1;
    internal static bool Fresh(long requested, long now) =>
        now >= requested && Allow(Rule.Fresh, now - requested, 0, 0, 0, 0) == 1;
    internal static bool Desktop(long request, long current, long initial) =>
        Allow(Rule.Desktop, request, current, initial, 0, 0) == 1;
    internal static bool RejectRebind(ServiceConsole previous, bool lost, ServiceConsole next) =>
        Allow(Rule.Rebind, previous.Generation, next.Generation, 0, 0,
            next.Mode == ReceiverMode.Registered && (previous.Transport != null || lost) ? 1 : 0) != 0;
    internal static bool CanRetire(long age, bool same) => Allow(Rule.Retire, age, 0, 0, 0, same ? 1 : 0) == 1;
}
#endif
