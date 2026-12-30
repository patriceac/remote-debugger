#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Serialized by MaintenanceSession.stateLock. Only the host holds the pipe or
// the broker-issued lease identifier. A read of Status never opens a lease.
internal sealed class NativeMaintenanceState
{
    internal enum Event { Enable = 1, Disable, Begin, Opened, Error, Reset, Dispose, Cancel }
    private enum Phase { Initial, Checking, Opening, Ready, Disabled, Denied, Ended, Failed, Closed }
    [StructLayout(LayoutKind.Sequential)]
    private struct Lease
    {
        internal ulong Generation;
        internal Phase Phase;
        internal int Broker, Provisioned;
    }

    private delegate int Advance(ref Lease lease, Event action, ulong attempt, int facts);
    private delegate int ReadStatus(int enabled, int admin, int worker, int desktop);
    private delegate int AdminRole(int type, int member, int denyOnly);
    private delegate int Scope(int worker, int presence, int shared, int admin);
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_maintenance_step");
    private static readonly ReadStatus Read = NativeFrames.Export<ReadStatus>("rd_maintenance_status");
    private static readonly AdminRole Role = NativeFrames.Export<AdminRole>("rd_broker_admin_role");
    private static readonly Scope Check = NativeFrames.Export<Scope>("rd_maintenance_scope");
    private Lease lease;
    internal ulong Generation => lease.Generation;

    internal static bool IsAdmin(int type, bool member, bool denyOnly) =>
        Role(type, member ? 1 : 0, denyOnly ? 1 : 0) == 1;

    internal static bool CanMaintain(bool admin, bool shared) =>
        Check(UnattendedSupport.IsWorker ? 1 : 0, UnattendedSupport.IsPresence ? 1 : 0, shared ? 1 : 0, admin ? 1 : 0) == 1;

    internal static void ValidateLease(string id, Reply reply)
    {
        var data = reply.Data;
        if (reply.Id != id || !Guid.TryParseExact(data.Str("leaseId"), "N", out _))
            throw new InvalidDataException("Invalid maintenance lease reply.");
        if (!data.TryGetProperty("protocolVersion", out _)) return;
        using var self = System.Diagnostics.Process.GetCurrentProcess();
        if (data.Int("processId") != self.Id || self.SessionId <= 0 || data.Int("sessionId") != self.SessionId ||
            !data.GetProperty("active").GetBoolean())
            throw new InvalidDataException("The maintenance lease does not belong to this desktop.");
    }

    internal bool Apply(ref MaintenanceSessionStatus status, Event action, ulong attempt = 0,
        bool admin = false, bool connected = false, string? detail = null)
    {
        if (Step(ref lease, action, attempt, (admin ? 1 : 0) | (connected ? 2 : 0)) == 0) return false;
        string message = lease.Phase switch
        {
            Phase.Checking => "Checking Remote Debugger service readiness.",
            Phase.Opening or Phase.Ended => "Remote Debugger service maintenance ended.",
            Phase.Ready => "Remote Debugger service maintenance is ready.",
            Phase.Disabled => MaintenanceSession.DisabledMessage,
            Phase.Denied => WindowsAdmin.Required,
            Phase.Failed => detail!,
            Phase.Closed => "Remote Debugger service maintenance ended with the agent session.",
            _ => throw new InvalidDataException("Invalid maintenance state.")
        };
        bool active = lease.Phase == Phase.Ready;
        Volatile.Write(ref status, new(active, lease.Broker == 1, lease.Provisioned == 0, message, active ? detail : null));
        return true;
    }

    internal static MaintenanceSessionStatus Status(MaintenanceSessionStatus status, bool enabled, bool admin, bool desktop) =>
        Read(enabled ? 1 : 0, admin ? 1 : 0, UnattendedSupport.IsWorker ? 1 : 0, desktop ? 1 : 0) switch
        {
            0 => status,
            1 => status with { InputReady = true },
            _ => new(false, status.BrokerAvailable, false, WindowsAdmin.Required)
        };
}
#endif
