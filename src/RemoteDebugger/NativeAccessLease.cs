#if RD_NATIVE_DESKTOP
using System.Net;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// One instance under the receiver's authLock. The host checks controller,
// mobile key and lifetime identity again after each asynchronous HTTPS call.
[StructLayout(LayoutKind.Sequential)]
internal struct NativeAccessLease
{
    private long until, nextCheck;
    private enum Event { Bind, Request, Response, Watch, End }
    internal enum Decision { Deny, Current, Check, Remove, Revoke, Reset, Terminate }
    [Flags] private enum Evidence { Matching = 1, Force = 2, Mobile = 4, Presence = 8 }
    private delegate int Advance(ref NativeAccessLease lease, Event action, long now, int status, Evidence facts);
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_access_lease");
    private Decision Apply(Event action, bool matching, Evidence flags = 0, int status = 0) =>
        (Decision)Step(ref this, action, Environment.TickCount64, status, flags | (matching ? Evidence.Matching : 0));
    internal void Bind(bool active) => Apply(Event.Bind, active);
    internal Decision Request(bool matching, bool force) => Apply(Event.Request, matching, force ? Evidence.Force : 0);
    internal Decision Response(HttpStatusCode status, bool matching) => Apply(Event.Response, matching, status: (int)status);
    internal Decision End(bool mobile, bool presence) => Apply(Event.End, true,
        (mobile ? Evidence.Mobile : 0) | (presence ? Evidence.Presence : 0));

    internal bool Due(bool paired, out int delay)
    {
        int interval = Step(ref this, Event.Watch, Environment.TickCount64, 0, paired ? Evidence.Matching : 0);
        delay = Math.Abs(interval);
        return interval < 0;
    }
}
#endif
