#if RD_NATIVE_DESKTOP
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using Microsoft.Win32.SafeHandles;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Rust owns each local pipe and the framed request loop. The host lends the
// existing verified Windows identity and typed handlers for one connection.
internal static class NativeSupportBroker
{
    internal static readonly nint Module = SupportInstaller.UpdateGuard.LoadService();
    private delegate void Client(nint pipe, int pid, long ticks, int session, nint sid, nint image);
    private delegate int Exchange(nint body, int length, out nint result, ref int mode);
    private delegate int Listener(byte[] security, SafeWaitHandle stop, SafeWaitHandle ready, Client accept);
    private delegate void Pump(nint pipe, SafeWaitHandle stop, Exchange exchange);
    private delegate int Schedule(byte[] operation, int length, int flags, out int slot);
    private static T Export<T>(string name) where T : Delegate =>
        Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(Module, name));
    private static readonly Listener Listen = Export<Listener>("rd_broker_listen");
    private static readonly Pump Serve = Export<Pump>("rd_broker_pump");
    private static readonly Schedule Check = Export<Schedule>("rd_broker_route");
    internal delegate ulong Epoch();
    internal static readonly Epoch Generation = Export<Epoch>("rd_session_generation");
    private delegate int AdminRole(int elevation, int member, int denyOnly);
    private static readonly AdminRole ConsoleRole = Export<AdminRole>("rd_broker_admin_role");
    internal static bool IsAdmin(int kind, bool member, bool denyOnly) =>
        ConsoleRole(kind, member ? 1 : 0, denyOnly ? 1 : 0) == 1;

    private delegate int Target(int pid);
    private delegate int Receive(int worker, nint payload, int length);
    private delegate int Standby(byte[] security, SafeWaitHandle stop, Target target, Receive receive);
    private delegate int QueueAction(int operation, int worker, nint data, int length);
    private static readonly Standby Handoff = Export<Standby>("rd_standby_listen");
    private static readonly QueueAction Queue = Export<QueueAction>("rd_standby_queue");

    internal static Task ListenStandby(UnattendedSupportHost host, CancellationToken lifetime)
    {
        var security = SupportPipeSecurity.Create(UnattendedSupport.SystemSid).GetSecurityDescriptorBinaryForm();
        return Task.Factory.StartNew(() =>
        {
            int error = Handoff(security, lifetime.WaitHandle.SafeWaitHandle, pid =>
            {
                try { ServiceProcessIdentity.VerifyStandby(pid); return host.NativeTarget; }
                catch { return -1; }
            }, (worker, body, size) =>
            {
                try { return host.AcceptStandby(worker, body, size); }
                catch { return 0; }
            });
            if (error != 0) throw new System.ComponentModel.Win32Exception(error);
        }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
    }

    internal static void Reset() => Queue(0, 0, 0, 0);
    internal static int Pending => Queue(1, 0, 0, 0);
    internal static int Push(int worker, nint body, int length) => Queue(2, worker, body, length);
    internal static unsafe NativeDelivery[]? Drain()
    {
        if (Pending < 0) return null;
        byte[] bytes = System.Buffers.ArrayPool<byte>.Shared.Rent(65536);
        try
        {
            int count;
            fixed (byte* data = bytes) count = Queue(3, 0, (nint)data, 65536);
            if (count < 0) throw new InvalidDataException("Invalid standby handoff.");
            return count == 0 ? null : JsonSerializer.Deserialize<NativeDelivery[]>(bytes.AsSpan(0, count), Json.Options);
        }
        finally { System.Buffers.ArrayPool<byte>.Shared.Return(bytes, clearArray: true); }
    }

    internal static BrokerJob Route(Request request, VerifiedProcessIdentity caller,
        UnattendedSupportHost unattended, out bool keepAlive, CancellationTokenSource deadline)
    {
        if (request.Operation is not { Length: > 0 and <= 128 }) throw new ArgumentException("Invalid broker operation.");
        byte[] op = Encoding.UTF8.GetBytes(request.Operation);
        bool locked = unattended.IsLockScreenWorker(caller);
        bool current = locked && request.Operation != "unattended.attach" && unattended.IsCurrentSignInHelper(caller);
        int flags = (caller.SessionId == 0 ? 1 : 0) | (locked ? 2 : 0) | (current ? 4 : 0) |
            (request.KeepAlive ? 8 : 0) | (unattended.Owns(caller) ? 16 : 0) |
            (unattended.Enabled ? 32 : 0) | (caller.UserSid == UnattendedSupport.SystemSid ? 64 : 0);
        int plan = Check(op, op.Length, flags, out int slot) switch
        {
            -1 => throw new UnauthorizedAccessException("Machine presence cannot perform privileged operations."),
            -2 => throw new UnauthorizedAccessException("This connection is limited to Windows sign-in."),
            -4 => throw new UnauthorizedAccessException("Automatic WAN requires an interactive agent."),
            -5 => throw new UnauthorizedAccessException("Unrecognized unattended agent."),
            <= 0 => throw new ArgumentException("Invalid broker operation."),
            int value => value
        };
        deadline.CancelAfter(TimeSpan.FromSeconds(plan & 0xffff));
        keepAlive = (plan & 0x10000) != 0;
        return BrokerJobs.Bind(slot, request.Operation);
    }

    internal delegate Task<Reply?> Refresh(Request request);
    internal delegate Task<Reply?> Dispatch(NamedPipeServerStream pipe, VerifiedProcessIdentity caller,
        Request request, CancellationTokenSource deadline, Action<Refresh> restrict);

    internal static Task Start(SupportConfiguration config, UnattendedSupportHost unattended,
        Dispatch dispatch, CancellationToken lifetime)
    {
        var security = SupportPipeSecurity.Create(config.RegisteredUserSid).GetSecurityDescriptorBinaryForm();
        using var ready = new ManualResetEvent(false);
        var stop = lifetime.WaitHandle.SafeWaitHandle;
        var started = ready.SafeWaitHandle;
        var server = Task.Factory.StartNew(() =>
        {
            int error = Listen(security, stop, started, (raw, pid, ticks, session, sid, image) =>
            {
                try
                {
                    using var handle = new SafePipeHandle(raw, ownsHandle: false);
                    using var pipe = new NamedPipeServerStream(PipeDirection.InOut, true, true, handle);
                    var identity = new VerifiedProcessIdentity(pid, ticks, session,
                        Marshal.PtrToStringUni(sid)!, Path.GetFullPath(Marshal.PtrToStringUni(image)!));
                    var caller = SupportPipeIdentity.VerifyIdentity(identity, config, unattended.Owns);
                    if (caller.SessionId > 0 && !unattended.Owns(caller)) unattended.NoteWorkspace(caller);
                    Handle(pipe, caller, dispatch, stop, lifetime);
                }
                catch (Exception ex)
                {
                    // A client cannot take down the listener or unwind through native code.
                    System.Diagnostics.Trace.WriteLine("Support client rejected: " + ex.GetType().Name);
                }
            });
            if (error != 0) throw new System.ComponentModel.Win32Exception(error);
        }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
        if (WaitHandle.WaitAny([ready, ((IAsyncResult)server).AsyncWaitHandle], 10000) != 0)
        {
            if (server.IsCompleted) server.GetAwaiter().GetResult();
            throw new IOException("The support broker did not open its local pipe.");
        }
        return server;
    }

    private static unsafe void Handle(NamedPipeServerStream pipe, VerifiedProcessIdentity caller,
        Dispatch dispatch, SafeWaitHandle stop, CancellationToken lifetime)
    {
        GCHandle pinned = default;
        Refresh? refresh = null;
        int Respond(nint body, int length, out nint result, ref int mode)
        {
            result = 0;
            try
            {
                if (pinned.IsAllocated) pinned.Free();
                string? id = null;
                Reply? reply;
                bool keep = false;
                try
                {
                    if (length is <= 0 or > Wire.MaxFrame) throw new InvalidDataException("Invalid frame length.");
                    var request = JsonSerializer.Deserialize<Request>(new ReadOnlySpan<byte>((void*)body, length), Json.Options)
                        ?? throw new InvalidDataException("Empty message.");
                    id = request.Id;
                    if (mode == 1 && refresh != null)
                        reply = refresh(request).GetAwaiter().GetResult();
                    else if (mode == 0 && refresh == null)
                    {
                        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(lifetime);
                        deadline.CancelAfter(TimeSpan.FromSeconds(35));
                        reply = dispatch(pipe, caller, request, deadline, handler => refresh = handler)
                            .GetAwaiter().GetResult();
                        if (refresh != null) mode = 1;
                    }
                    else return 0;
                    if (reply == null) return 0;
                    keep = reply.KeepAlive || mode == 1;
                }
                catch (Exception ex)
                {
                    string code = ex switch
                    {
                        UnauthorizedAccessException => "broker_identity_rejected",
                        OperationCanceledException => "broker_cancelled",
                        ArgumentException or InvalidDataException or JsonException => "broker_invalid_request",
                        _ => "broker_operation_failed"
                    };
                    reply = Reply.Failure(id ?? Guid.NewGuid().ToString(), code, ex.Message);
                }
                var bytes = JsonSerializer.SerializeToUtf8Bytes(reply, Json.Options);
                if (bytes.Length > Wire.MaxFrame) return 0;
                pinned = GCHandle.Alloc(bytes, GCHandleType.Pinned);
                result = pinned.AddrOfPinnedObject();
                return keep ? bytes.Length : -bytes.Length;
            }
            catch { return 0; }
        }
        try { Serve(pipe.SafePipeHandle.DangerousGetHandle(), stop, Respond); }
        finally { if (pinned.IsAllocated) pinned.Free(); }
    }
}
#endif
