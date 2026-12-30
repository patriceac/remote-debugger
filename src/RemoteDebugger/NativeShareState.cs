#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// One cache per broker. Access it under the same lock as the desktop process record.
[StructLayout(LayoutKind.Sequential)]
internal unsafe struct NativeShareState
{
    private long generation;
    private int session;
    // ushort keeps the inline UTF-16 arrays blittable under the Windows ABI.
    private fixed ushort sid[256];
    private fixed ushort controller[64];

    private enum Action { Reset, Check, Remember, Machine }
    private delegate int Transition(ref NativeShareState state, Action action, long expected, int session,
        char* sid, int sidLength, char* controller, int controllerLength);
    private static readonly Transition Move = Marshal.GetDelegateForFunctionPointer<Transition>(
        NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_share_state"));

    internal enum PendingEvent { Prepare, BeforeLaunch, Take }
    internal enum PendingAction { Discard, Keep, Start, Reuse }
    private delegate PendingAction PendingPlan(PendingEvent phase, int session, int sidLength,
        int observedSession, int sameUser, int cancelled, int locked, int enabled);
    private static readonly PendingPlan Plan = Marshal.GetDelegateForFunctionPointer<PendingPlan>(
        NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_share_pending"));

    internal static PendingAction Pending(PendingEvent phase, int session, string? sid, int observedSession,
        string? observedSid, bool cancelled = false, bool locked = false, bool enabled = false) =>
        Plan(phase, session, sid?.Length ?? 0, observedSession, sid == observedSid ? 1 : 0,
            cancelled ? 1 : 0, locked ? 1 : 0, enabled ? 1 : 0);

    internal readonly long Generation => generation;
    internal void Reset() => Move(ref this, Action.Reset, 0, 0, null, 0, null, 0);
    internal bool IsApproved(int id, string user, string peer) => Apply(Action.Check, generation, id, user, peer);
    internal bool Remember(long expected, int id, string user, string peer, bool machine) =>
        Apply(machine ? Action.Machine : Action.Remember, expected, id, user, peer);

    private bool Apply(Action action, long expected, int id, string user, string peer)
    {
        fixed (char* userData = user, peerData = peer)
            return Move(ref this, action, expected, id, userData, user.Length, peerData, peer.Length) == 1;
    }
}
#endif
