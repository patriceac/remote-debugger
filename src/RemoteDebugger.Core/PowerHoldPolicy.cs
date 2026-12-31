#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
#endif

namespace RemoteDebugger.Core;

/// <summary>Decides when an agent's authenticated session needs the system awake.</summary>
public static class PowerHoldPolicy
{
#if RD_NATIVE_DESKTOP
    private delegate int Decision(int paired, [MarshalAs(UnmanagedType.LPWStr)] string state, int length);
    private static readonly Decision Active = NativeSecurity.Export<Decision>("rd_power_active");

    public static bool ShouldHoldForAgent(SupportSessionSnapshot session) =>
        Active(session.HasPaired ? 1 : 0, session.State, session.State?.Length ?? 0) == 1;
#else
    /// <summary>Keep the machine awake for support, updates and reconnect grace.</summary>
    public static bool ShouldHoldForAgent(SupportSessionSnapshot session) =>
        session.HasPaired && (session.State is "connected" or "updating" or "reconnecting");
#endif
}
