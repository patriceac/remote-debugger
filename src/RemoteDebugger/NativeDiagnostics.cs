#if RD_NATIVE_DESKTOP
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

internal static class NativeDiagnostics
{
    internal enum Query { Network = 1, Services, Application, System }
    private delegate int Cancelled();
    private delegate void Output(nint text, int length);
    private delegate int Collect(Query query, int count, Cancelled cancelled, Output output);
    private delegate int Visit(int pid, nint name, int length, int handle);
    private delegate int Windows(int pid, Visit visit);
    private static readonly Windows ListWindows = NativeFrames.Export<Windows>("rd_diagnostic_windows");
    private static readonly Collect Read = NativeFrames.Export<Collect>("rd_diagnostics");

    internal static Task<object[]> WindowsAsync(int filter, CancellationToken ct) => Task.Run(() =>
    {
        var result = new List<object>();
        Exception? error = null;
        int hr = ListWindows(filter, (pid, text, length, handle) =>
        {
            if (ct.IsCancellationRequested) return 1;
            try
            {
                result.Add(new { pid, name = length == 0 ? "" : Marshal.PtrToStringUni(text, length), handle });
                return 0;
            }
            catch (Exception ex) { error = ex; return 1; }
        });
        ct.ThrowIfCancellationRequested();
        if (error != null) System.Runtime.ExceptionServices.ExceptionDispatchInfo.Throw(error);
        Marshal.ThrowExceptionForHR(hr);
        return result.ToArray();
    }, ct);

    // Keep the command envelope for existing clients. These queries run inside the receiver.
    internal static Task<object> ReadAsync(Query query, int count, CancellationToken ct) => Task.Run<object>(() =>
    {
        ct.ThrowIfCancellationRequested();
        string stdout = "";
        int error = Read(query, count, () => ct.IsCancellationRequested ? 1 : 0,
            (text, length) => stdout = Marshal.PtrToStringUni(text, length));
        ct.ThrowIfCancellationRequested();
        return new { pid = Environment.ProcessId, exitCode = error == 0 ? 0 : 1, stdout,
            stderr = error == 0 ? "" : new Win32Exception(error).Message };
    }, ct);
}
#endif
