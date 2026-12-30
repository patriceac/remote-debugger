#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// Only called inside the installed broker. The service loader pins the signed module.
internal static unsafe class NativeBrokerIdentity
{
    [StructLayout(LayoutKind.Sequential)]
    private struct Identity
    {
        internal int Pid, Session;
        internal long Ticks;
        internal char* Sid;
        internal char* Image;
        internal int SidLength, ImageLength;
    }

    private delegate int Verify(int kind, in Identity actual, in Identity expected);
    private static readonly Verify Check = Marshal.GetDelegateForFunctionPointer<Verify>(
        NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_broker_identity"));

    internal static bool IsWorker(VerifiedProcessIdentity actual, VerifiedProcessIdentity? expected) =>
        expected != null && Matches(1, actual, expected);

    internal static bool IsRegistered(VerifiedProcessIdentity actual, SupportConfiguration configuration) =>
        Matches(2, actual, new(0, 0, 0, configuration.RegisteredUserSid, configuration.RegisteredApplicationPath));

    private static bool Matches(int kind, VerifiedProcessIdentity actual, VerifiedProcessIdentity expected)
    {
        // Keep the host's Win32 path normalization and invariant ordinal casing for
        // provisioning only. Worker records must match byte for byte, including case.
        // Invariant casing can fold a non-ASCII letter (such as long s) to an
        // ASCII character that OrdinalIgnoreCase would reject. Never widen a key.
        static string Fold(string value)
        {
            string key = value.ToUpperInvariant();
            return value.Equals(key, StringComparison.OrdinalIgnoreCase) ? key : value;
        }
        string PathKey(string path) => kind == 2 ? Fold(Path.GetFullPath(path)) : path;
        string SidKey(string sid) => kind == 2 ? Fold(sid) : sid;
        var a = PathKey(actual.ExecutablePath);
        var b = PathKey(expected.ExecutablePath);
        var sa = SidKey(actual.UserSid);
        var sb = SidKey(expected.UserSid);
        fixed (char* sid = sa, registeredSid = sb, image = a, registeredImage = b)
        {
            var peer = new Identity { Pid = actual.ProcessId, Session = actual.SessionId, Ticks = actual.StartTicks,
                Sid = sid, Image = image, SidLength = sa.Length, ImageLength = a.Length };
            var reference = new Identity { Pid = expected.ProcessId, Session = expected.SessionId, Ticks = expected.StartTicks,
                Sid = registeredSid, Image = registeredImage, SidLength = sb.Length, ImageLength = b.Length };
            return Check(kind, in peer, in reference) == 1;
        }
    }
}
#endif
