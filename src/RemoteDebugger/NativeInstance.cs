#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    internal string LocalTargetId => localTargetId;
}

internal sealed partial class SingleInstance
{
    private delegate nint Open(byte[] scope, nuint length);
    private delegate int ActionCall(nint host);
    private delegate int Post(nint request, nint json, nuint length);
    private delegate int Listen(nint host, byte[] target, nuint length, Post post);
    private delegate void Reply(nint request, byte[] json, nuint length);
    private delegate void Close(nint host);
    private delegate int Signal();
    private delegate int Emit(nint json, nuint length);
    private delegate int Send(byte[] json, nuint length, Signal cancel, Emit emit);

    private static readonly Open Create = NativeFrames.Export<Open>("rd_instance_open");
    private static readonly ActionCall Acquire = NativeFrames.Export<ActionCall>("rd_instance_acquire");
    private delegate nint Take();
    private static readonly Take Primary = NativeFrames.Export<Take>("rd_instance_take_primary");
    private static readonly Listen Start = NativeFrames.Export<Listen>("rd_instance_listen");
    private static readonly Reply Complete = NativeFrames.Export<Reply>("rd_instance_reply");
    private static readonly Close Release = NativeFrames.Export<Close>("rd_instance_close");
    private static readonly Send Dispatch = NativeFrames.Export<Send>("rd_instance_send_v2");
    private readonly CancellationTokenSource lifetime = new();
    // The single native listener is the only writer. Release joins it before
    // Dispose waits for any outstanding reply to leave the staged module.
    private readonly List<Task> pending = [];
    private readonly string? root;
    private nint host;
    private Post? post;

    private SingleInstance(string? scope) => root = scope;

    public static SingleInstance ForCurrentSession(bool loopbackOnly, string? dataRoot) =>
        new(loopbackOnly && !string.IsNullOrWhiteSpace(dataRoot) ? Path.GetFullPath(dataRoot) : null);

    public bool TryAcquire()
    {
        ObjectDisposedException.ThrowIf(lifetime.IsCancellationRequested, this);
        if (host == 0)
        {
            var bytes = Encoding.UTF8.GetBytes(root ?? "");
            host = Create(bytes, (nuint)bytes.Length);
        }
        return Acquire(host) switch
        {
            1 => true,
            0 => false,
            _ => throw new IOException("Cannot acquire the desktop workspace.")
        };
    }

    internal static SingleInstance TakePrimary()
    {
        var instance = new SingleInstance(null) { host = Primary() };
        if (instance.host == 0) throw new IOException("Missing primary workspace claim.");
        return instance;
    }

    public void StartListening(Action activate, Func<LocalCommand, CancellationToken, Task<ConnectedReply>> local)
    {
        if (host == 0 || post != null) throw new InvalidOperationException("Only the primary desktop instance may listen once.");
        var target = Encoding.UTF8.GetBytes((local.Target as MainForm)?.LocalTargetId ?? "local-" + Guid.NewGuid().ToString("N"));
        post = (request, json, size) =>
        {
            try
            {
                if (lifetime.IsCancellationRequested) return 0;
                if (request == 0) activate();
                else
                {
                    var command = JsonSerializer.Deserialize<LocalCommand>(Marshal.PtrToStringUTF8(json, checked((int)size)), Json.Options)!;
                    pending.RemoveAll(static task => task.IsCompleted);
                    pending.Add(CompleteAsync(request, command, local));
                }
                return 1;
            }
            catch { return 0; } // Never unwind through the native listener.
        };
        if (Start(host, target, (nuint)target.Length, post) != 1) throw new IOException("Cannot open the local workspace listener.");
    }

    private async Task CompleteAsync(nint request, LocalCommand command, Func<LocalCommand, CancellationToken, Task<ConnectedReply>> local)
    {
        byte[] response = [];
        try
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
            timeout.CancelAfter(TimeSpan.FromSeconds(command.TimeoutSeconds));
            var reply = await local(command, timeout.Token).WaitAsync(timeout.Token).ConfigureAwait(false);
            response = JsonSerializer.SerializeToUtf8Bytes(reply, Json.Options);
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); }
        finally { Complete(request, response, (nuint)response.Length); }
    }

    internal Task<ConnectedReply> SendLocalAsync(LocalCommand request, CancellationToken ct) => Task.Run(() =>
    {
        byte[] input = JsonSerializer.SerializeToUtf8Bytes(new { root, command = request, interactive = Environment.UserInteractive }, Json.Options);
        string? output = null;
        int Copy(nint json, nuint length)
        {
            try { output = Marshal.PtrToStringUTF8(json, checked((int)length)); return 1; }
            catch { return 0; }
        }
        return Dispatch(input, (nuint)input.Length, () => ct.IsCancellationRequested ? 1 : 0, Copy) switch
        {
            1 when output != null => JsonSerializer.Deserialize<ConnectedReply>(output, Json.Options) ?? throw new InvalidDataException(),
            -1 => throw new UnauthorizedAccessException("Cannot verify the local desktop."),
            -2 => throw new OperationCanceledException(ct),
            -3 => throw new RemoteOperationException("invalid_reply", "The local desktop did not confirm the requested target."),
            _ => throw new IOException("Cannot reach the local desktop.")
        };
    }, ct);

    public void Dispose()
    {
        if (lifetime.IsCancellationRequested) return;
        lifetime.Cancel();
        Release(host);
        GC.KeepAlive(post);
        Task.WhenAll(pending).GetAwaiter().GetResult();
        host = 0;
        lifetime.Dispose();
    }
}
#endif
