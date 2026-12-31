#if RD_NATIVE_DESKTOP
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
using static RemoteDebugger.SupportInstaller.UpdateGuard;

namespace RemoteDebugger;

internal static class NativeServiceControl
{
    private delegate int ActionCall();
    private delegate int Register([MarshalAs(UnmanagedType.LPWStr)] string sid, int length);
    private delegate int Ensure(SafeWaitHandle cancel);
    private delegate int InspectService(int standby, int pipeProcessId);

    private static void Check(int error)
    {
        if (error == 1460) throw new System.TimeoutException("The support service did not reach the requested state in time.");
        if (error != 0) throw new Win32Exception(error);
    }

    internal static bool HasStandby
    {
        get
        {
            int result = WithInstallModule<ActionCall, int>("rd_service_standby", call => call());
            if (result < 0) throw new Win32Exception(-result);
            return result == 1;
        }
    }

    internal static void Configure(string sid) =>
        Check(WithInstallModule<Register, int>("rd_service_configure", call => call(sid, sid.Length)));

    internal static void Start() =>
        Check(WithInstallModule<ActionCall, int>("rd_service_start", call => call()));

    internal static void StopExisting() =>
        Check(WithInstallModule<ActionCall, int>("rd_service_stop_existing", call => call()));

    internal static void Remove() =>
        Check(WithInstallModule<ActionCall, int>("rd_service_remove", call => call()));

    internal static void EnsureQueryAccess() =>
        Check(WithInstallModule<ActionCall, int>("rd_service_query_access", call => call()));

    internal static void WaitReady() =>
        Check(WithInstallModule<ActionCall, int>("rd_service_wait_ready", call => call()));

    internal static void EnsureRunning(CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        int result = NativeFrames.Export<Ensure>("rd_service_ensure_running")(ct.WaitHandle.SafeWaitHandle);
        if (result == 1223) ct.ThrowIfCancellationRequested();
        Check(result);
    }

    internal static void Verify(bool standby, int pipeProcessId)
    {
        int Read(InspectService call) => call(standby ? 1 : 0, pipeProcessId);
        // Provisioning and rollback may be between desktop slots.
        int error = Native.IsElevated() || !NativeStandby.Installed
            ? WithInstallModule<InspectService, int>("rd_service_inspect", Read)
            : Read(NativeFrames.Export<InspectService>("rd_service_inspect"));
        if (error == 5) throw new UnauthorizedAccessException("The pipe does not match the provisioned Windows service.");
        Check(error);
    }
}
#endif
