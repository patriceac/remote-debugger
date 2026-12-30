#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;

namespace RemoteDebugger;

internal static class NativeConsole
{
    [StructLayout(LayoutKind.Sequential)]
    internal struct Lease
    {
        internal long Deadline, RetryAt;
        internal int Session, Pending, Replaced, Closing;
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct Observation
    {
        internal long Now;
        internal ReceiverMode PreviousMode;
        internal int PreviousSession;
        internal ReceiverMode Mode;
        internal int Session, LoggedOff, SameUser, Watch, Sharing, Helper, HelperMatches,
            PreparedMatches, PreparedGeneration, UserPresent;
    }

    [Flags]
    internal enum Change
    {
        CancelPreparation = 1, Retire = 2, Changed = 4, KeepRegistered = 8,
        Reuse = 16, SignIn = 32, Prepare = 64
    }
    internal enum Launch { None, SignIn, Warmup }
    [Flags]
    internal enum Attachment
    {
        Owner = 1, Helper = 2, LockOnly = 4, Transition = 8, ChangeNotice = 16, Video = 32
    }
    internal delegate int CurrentCall(int caller, int session, int loggedOff, int verified, int relay);
    internal delegate Attachment AttachCall(in Lease lease, long now, ReceiverMode mode, int session,
        int caller, int transport, int changeSession, int signedOut);
    internal delegate Change ObserveCall(ref Lease lease, in Observation observation);
    internal delegate void ExitedCall(ref Lease lease, long now, int code);
    internal delegate Launch HelperCall(in Lease lease, ReceiverMode mode, int session, int running, long now, long signedOutAt);
    internal delegate int ConnectionCall(ReceiverMode mode, int session, int owner, int alive);
    internal delegate int LockCall(int session);
    private unsafe delegate int IdentityCall(out int session, char* sid);
    private static readonly IdentityCall Identity = Export<IdentityCall>("rd_console_identity");
    internal static readonly LockCall Locked = Export<LockCall>("rd_console_locked");

    internal static unsafe (int Id, string? UserSid) Read()
    {
        char* sid = stackalloc char[256];
        new Span<char>(sid, 256).Clear();
        int error = Identity(out int id, sid);
        if (error != 0) throw new System.ComponentModel.Win32Exception(error, "Cannot determine the console user.");
        return (id, sid[0] == 0 ? null : new string(sid));
    }

    private static T Export<T>(string name) where T : Delegate =>
        Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(NativeSupportBroker.Module, name));
    internal static readonly ObserveCall Observe = Export<ObserveCall>("rd_console_observe");
    internal static readonly ExitedCall Exited = Export<ExitedCall>("rd_console_exited");
    internal static readonly HelperCall Helper = Export<HelperCall>("rd_console_helper");
    internal static readonly ConnectionCall Connection = Export<ConnectionCall>("rd_console_connection");
    internal static readonly CurrentCall Current = Export<CurrentCall>("rd_console_current");
    internal static readonly AttachCall Attach = Export<AttachCall>("rd_console_attach");
}
#endif
