#if RD_NATIVE_DESKTOP
using System.Net.Sockets;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// One completion per submission. Rust copies the input before Start returns
// and lends the result only for the duration of Complete.
internal static class NativeIo
{
    internal readonly record struct Reply(ulong Handle, byte[] Data);
    private delegate int Completion(nint context, int status, ulong handle, nint data, nuint length);
    private unsafe delegate ulong Submit(int op, ulong handle, byte* input, nuint size, int arg, nint context, Completion done);
    private delegate void Stop(ulong id);
    private delegate void Release(int op, ulong handle);

    private static readonly Submit Start = NativeFrames.Export<Submit>("rd_io_start");
    private static readonly Stop Cancel = NativeFrames.Export<Stop>("rd_io_cancel");
    private static readonly Release DisposeHandle = NativeFrames.Export<Release>("rd_io_close");
    private static readonly Completion Done = Complete;

    internal static void Close(int op, ulong handle)
    {
        if (handle != 0) DisposeHandle(op, handle);
    }

    private sealed class Pending(CancellationToken token) : TaskCompletionSource<Reply>(TaskCreationOptions.RunContinuationsAsynchronously)
    {
        internal readonly CancellationToken Token = token;
        internal ulong Id;
    }

    internal static unsafe Task<Reply> RunAsync(int op, ulong handle, ReadOnlyMemory<byte> input, int arg, CancellationToken ct)
    {
        if (ct.IsCancellationRequested) return Task.FromCanceled<Reply>(ct);
        var pending = new Pending(ct);
        var context = GCHandle.Alloc(pending);
        try
        {
            fixed (byte* p = input.Span)
                pending.Id = Start(op, handle, p, (nuint)input.Length, arg, GCHandle.ToIntPtr(context), Done);
            if (pending.Id == 0) throw new IOException("Unable to start Windows network transport.");
        }
        catch { context.Free(); throw; }
        return !ct.CanBeCanceled || pending.Task.IsCompleted ? pending.Task : WaitAsync(pending);
    }

    private static async Task<Reply> WaitAsync(Pending pending)
    {
        using var reg = pending.Token.UnsafeRegister(static value => Cancel(((Pending)value!).Id), pending);
        return await pending.Task.ConfigureAwait(false);
    }

    private static int Complete(nint context, int status, ulong handle, nint data, nuint length)
    {
        var root = GCHandle.FromIntPtr(context);
        var pending = (Pending)root.Target!;
        try
        {
            if (status == -1) pending.TrySetCanceled(pending.Token);
            else if (status != 0)
                pending.TrySetException(new IOException("Network transport failed.", status > 0 ? new SocketException(status) : null));
            else
            {
                byte[] result = length == 0 ? [] : GC.AllocateUninitializedArray<byte>(checked((int)length));
                if (result.Length != 0) Marshal.Copy(data, result, 0, result.Length);
                return pending.TrySetResult(new(handle, result)) ? 1 : 0;
            }
            return 1;
        }
        catch (Exception ex) { pending.TrySetException(ex); return 0; }
        finally { root.Free(); }
    }
}
#endif
