#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace RemoteDebugger;

internal static class NativeSupervisor
{
    private static T Export<T>(string name) where T : Delegate =>
        Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_supervisor_" + name));
    private delegate ReceiverMode SelectMode(int session, int facts);
    internal delegate int Scan();
    private delegate int MonitorConsole(SafeWaitHandle stop, SafeWaitHandle changed, Scan scan);
    private delegate Change Classify(int reason, int session, int active, ReceiverMode mode);
    private delegate Worker PlanWorker(ReceiverMode mode, int facts);
    private delegate Desktop PlanDesktop(ReceiverMode mode, int facts);
    private delegate int PlanClaim(int facts);
    private delegate Release PlanRelease(ReceiverMode mode, int facts);
    private delegate Attach PlanAttach(ReceiverMode mode, int session, int caller, int facts);
    private delegate int Transition(ref Standby state, Event action, long now, int pending, int enabled);
    private static readonly SelectMode Mode = Export<SelectMode>("mode");
    private static readonly MonitorConsole Monitor = Export<MonitorConsole>("watch");
    private static readonly Classify ChangeFor = Export<Classify>("event");
    private static readonly PlanWorker WorkerFor = Export<PlanWorker>("worker");
    private static readonly PlanDesktop DesktopFor = Export<PlanDesktop>("desktop");
    private static readonly PlanClaim ClaimFor = Export<PlanClaim>("claim");
    private static readonly PlanRelease ReleaseFor = Export<PlanRelease>("release");
    private static readonly PlanAttach AttachFor = Export<PlanAttach>("attach");
    private static readonly Transition Move = Export<Transition>("standby");

    internal enum Change { Ignore, Scan, Logon, Logoff, ActiveLogoff, Clear }
    [Flags] internal enum Worker { ClearDirect = 1, EnsureService = 2, Stop = 4, Launch = 8 }
    [Flags] internal enum Desktop { Reset = 1, Start = 2 }
    internal enum Release { RejectHandoff = -2, RejectConnection, None, ClearPipe, Detach, Stop, StopPrevious, StopHandoff }
    [Flags] internal enum Attach { SignIn = 1, Desktop = 2, Drain = 4, Restore = 8 }
    private enum Event { Initialize, KeepActive, Delivery, Park, Accepting }

    internal static Task Watch(CancellationToken lifetime, AutoResetEvent changed, Scan scan)
    {
        var stop = lifetime.WaitHandle.SafeWaitHandle;
        return Task.Factory.StartNew(() =>
        {
            using (changed)
            {
                if (lifetime.IsCancellationRequested) return;
                try
                {
                    int error = Monitor(stop, changed.SafeWaitHandle, scan);
                    if (error != 0) throw new System.ComponentModel.Win32Exception(error);
                }
                catch (ObjectDisposedException) when (lifetime.IsCancellationRequested) { }
            }
        }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
    }

    internal static ReceiverMode ReceiverFor(bool enabled, int session, string? user, string owner, bool isPrivate, bool? locked) =>
        Mode(session, (enabled ? 1 : 0) | (user != null ? 2 : 0) | (user is { Length: > 0 } ? 4 : 0) |
            (user == owner ? 8 : 0) | (isPrivate ? 16 : 0) | (locked == true ? 32 : 0));
    internal static Change SessionEvent(SupportSessionChange change, ServiceConsole active) =>
        ChangeFor((int)change.Reason, change.SessionId, active.SessionId, active.Mode);
    internal static Worker Supervise(ReceiverMode mode, bool direct, bool service, bool worker, bool current, bool started, bool stale) =>
        WorkerFor(mode, (direct ? 1 : 0) | (service ? 2 : 0) | (worker ? 4 : 0) |
            (current ? 8 : 0) | (started ? 16 : 0) | (stale ? 32 : 0));
    internal static Desktop Login(ReceiverMode mode, bool changed, bool enrolled, bool ownerProfile, bool started, bool busy, bool named) =>
        DesktopFor(mode, (changed ? 1 : 0) | (enrolled ? 2 : 0) | (ownerProfile ? 4 : 0) |
            (started ? 8 : 0) | (busy ? 16 : 0) | (named ? 32 : 0));
    internal static bool CheckJournal(bool standby, bool enabled, bool busy, bool service, bool running) =>
        (ClaimFor((standby ? 1 : 0) | (enabled ? 2 : 0) | (busy ? 4 : 0) | (service ? 8 : 0) | (running ? 16 : 0)) & 1) != 0;
    internal static bool ReuseWorker(bool running, bool sameSession, bool liveHandoff, bool restart) =>
        (ClaimFor((running ? 16 : 0) | (sameSession ? 32 : 0) | (liveHandoff ? 64 : 0) | (restart ? 128 : 0)) & 2) != 0;
    internal static Release ReleaseDesktop(ReceiverMode mode, bool service, bool owner, bool current, bool previous,
        bool end, bool handoff, bool handoffOwner) =>
        ReleaseFor(mode, (service ? 1 : 0) | (owner ? 2 : 0) | (current ? 4 : 0) | (previous ? 8 : 0) |
            (end ? 16 : 0) | (handoff ? 32 : 0) | (handoffOwner ? 64 : 0));
    internal static Attach Attachment(ReceiverMode mode, int session, int caller, bool stopping, bool publishing, bool ready) =>
        AttachFor(mode, session, caller, (stopping ? 1 : 0) | (publishing ? 2 : 0) | (ready ? 4 : 0));

    // Opaque per-host state, accessed under the same lock as the handoff queue.
    [StructLayout(LayoutKind.Sequential)]
    internal struct Standby
    {
        private long activeUntil, lastDelivery;
        private int parking, reserved;

        public Standby() { this = default; Move(ref this, Event.Initialize, Environment.TickCount64, 0, 0); }
        internal void KeepActive() => Move(ref this, Event.KeepActive, Environment.TickCount64, 0, 0);
        internal void Delivered() => Move(ref this, Event.Delivery, Environment.TickCount64, 0, 0);
        internal bool TryPark(int pending, bool enabled) =>
            Move(ref this, Event.Park, Environment.TickCount64, pending, enabled ? 1 : 0) == 1;
        internal bool Accepting(int pending, bool enabled) =>
            Move(ref this, Event.Accepting, Environment.TickCount64, pending, enabled ? 1 : 0) == 1;
    }
}
#endif
