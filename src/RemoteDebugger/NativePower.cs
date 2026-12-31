#if RD_NATIVE_DESKTOP
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

internal static class NativePower
{
    private delegate nint Acquire(int update, out int error);
    private delegate void Free(nint lease);
    private delegate Plan Decide(int flags, long remaining, long countdown, int tracked, int changed);
    private static readonly Acquire Hold = NativeFrames.Export<Acquire>("rd_power_hold");
    private static readonly Free Release = NativeFrames.Export<Free>("rd_power_release");
    private static readonly Decide Next = NativeFrames.Export<Decide>("rd_power_plan");

    internal abstract class Lease : SafeHandle
    {
        protected Lease(bool update) : base(0, true)
        {
            SetHandle(Hold(update ? 1 : 0, out int error));
            if (IsInvalid) throw new Win32Exception(error, update
                ? "Windows could not hold system sleep during update."
                : "Windows could not keep this session awake.");
        }
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { Release(handle); return true; }
    }

    [Flags]
    internal enum Plan { Pending = 1, Preserve = 2, RememberUnlocked = 4, Track = 8, Cleanup = 16, Abandon = 32 }

    internal static Plan Evaluate(PowerJournal journal, DateTimeOffset now, int tracked = 0, int changed = 0,
        bool windowsShutdown = false, bool unlocked = false, bool returned = false) =>
        Next((journal.Issued ? 1 : 0) | (journal.Action == "restart" ? 2 : 0) |
            (journal.Restart != null ? 4 : 0) | (journal.OneTimeLogin ? 8 : 0) |
            (windowsShutdown ? 16 : 0) | (unlocked ? 32 : 0) | (returned ? 64 : 0),
            (journal.ExpiresUtc - now).Ticks, (journal.CountdownEndUtc - now).Ticks, tracked, changed);
}
#endif
