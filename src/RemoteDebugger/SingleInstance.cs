using System.Diagnostics;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using RemoteDebugger.Core;

namespace RemoteDebugger;

/// <summary>One desktop workspace per Windows user/session, across executable paths.</summary>
internal sealed partial class SingleInstance : IDisposable
{
#if !RD_NATIVE_DESKTOP
    private readonly Mutex mutex;
    private readonly string pipeName;
    private readonly CancellationTokenSource lifetime = new();
    private Task? listener;
    private bool ownsMutex;

    private SingleInstance(string identity)
    {
        mutex = new Mutex(false, @"Local\" + identity);
        pipeName = identity + ".activate";
    }

    public static SingleInstance ForCurrentSession(bool loopbackOnly, string? dataRoot)
    {
        using var user = WindowsIdentity.GetCurrent();
        using var process = Process.GetCurrentProcess();
        return new SingleInstance(IdentityFor(user.User!.Value, process.SessionId, loopbackOnly, dataRoot));
    }

#endif
    internal static string IdentityFor(string sid, int sessionId, bool loopbackOnly, string? dataRoot)
    {
        // The existing disconnected Lab hosts two PCs in one guest. Only its
        // loopback-only, explicitly separate data roots may have separate GUIs.
        string scope = loopbackOnly && !string.IsNullOrWhiteSpace(dataRoot)
            ? Path.TrimEndingDirectorySeparator(Path.GetFullPath(dataRoot)).ToUpperInvariant()
            : "desktop";
        return "RemoteDebugger.Gui." + Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes($"{sid}\n{sessionId}\n{scope}")));
    }

#if !RD_NATIVE_DESKTOP
    public bool TryAcquire()
    {
        if (ownsMutex) return true;
        try { ownsMutex = mutex.WaitOne(0); }
        catch (AbandonedMutexException) { ownsMutex = true; }
        return ownsMutex;
    }

    public async Task<bool> ActivateExistingAsync()
    {
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        try
        {
            await using var pipe = new NamedPipeClientStream(".", pipeName, PipeDirection.InOut,
                PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
            await pipe.ConnectAsync(deadline.Token).ConfigureAwait(false);
            var pid = new byte[4];
            await pipe.ReadExactlyAsync(pid, deadline.Token).ConfigureAwait(false);
            // A foreground second launch grants activation to the existing GUI.
            // The authenticated local pipe identifies the actual owning process.
            AllowSetForegroundWindow(BitConverter.ToInt32(pid));
            await pipe.WriteAsync(new byte[] { 1 }, deadline.Token).ConfigureAwait(false);
            var acknowledgement = new byte[1];
            await pipe.ReadExactlyAsync(acknowledgement, deadline.Token).ConfigureAwait(false);
            return acknowledgement[0] == 1;
        }
        catch (Exception ex) when (ex is IOException or OperationCanceledException or UnauthorizedAccessException) { return false; }
    }

    private static void CheckPeer(uint pid)
    {
        if (pid is 0 or > int.MaxValue) throw new UnauthorizedAccessException("Invalid local process.");
        var peer = ProcessIdentity.Capture((int)pid);
        using var self = Process.GetCurrentProcess();
        if (peer.SessionId != self.SessionId || !string.Equals(peer.ExecutablePath, Environment.ProcessPath, StringComparison.OrdinalIgnoreCase))
            throw new UnauthorizedAccessException("Use the same Remote Debugger installation and Windows session as the desktop.");
    }

    internal async Task<ConnectedReply> SendLocalAsync(LocalCommand request, CancellationToken ct)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(request.TimeoutSeconds));
        var token = deadline.Token;
        await using var pipe = new NamedPipeClientStream(".", pipeName, PipeDirection.InOut,
            PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly, TokenImpersonationLevel.Identification);
        try { await pipe.ConnectAsync(1500, token); }
        catch (TimeoutException) when (request.Operation == "local.status" && NativeStandby.WakeForLocalStatus())
        {
            await pipe.ConnectAsync(10000, token);
        }
        catch (TimeoutException) { throw new RemoteOperationException("local_unavailable", "Open Remote Debugger in this Windows session first."); }
        var hello = new byte[4];
        await pipe.ReadExactlyAsync(hello, token);
        if (!SupportPipeIdentity.GetNamedPipeServerProcessId(pipe.SafePipeHandle, out uint pid) || pid != BitConverter.ToUInt32(hello))
            throw new UnauthorizedAccessException("Cannot verify the local desktop.");
        CheckPeer(pid);
        await pipe.WriteAsync(new byte[] { 2 }, token);
        var ack = new byte[1];
        await pipe.ReadExactlyAsync(ack, token);
        if (ack[0] != 3) throw new RemoteOperationException("local_unsupported", "Update the desktop client to use local controls.");
        await Wire.WriteAsync(pipe, request, token);
        var reply = await Wire.ReadAsync<ConnectedReply>(pipe, token);
        if (reply.Id != request.Id || reply.Ok && request.TargetId.Length > 0 && reply.TargetId != request.TargetId)
            throw new RemoteOperationException("invalid_reply", "The local desktop did not confirm the requested target.");
        return reply;
    }

    public void StartListening(Action activate, Func<LocalCommand, CancellationToken, Task<ConnectedReply>> local)
    {
        if (!ownsMutex || listener != null) throw new InvalidOperationException("Only the primary desktop instance may listen once.");
        listener = ListenAsync(activate, local);
    }

    private async Task ListenAsync(Action activate, Func<LocalCommand, CancellationToken, Task<ConnectedReply>> local)
    {
        while (!lifetime.IsCancellationRequested)
        {
            try
            {
                await using var pipe = new NamedPipeServerStream(pipeName, PipeDirection.InOut, 1,
                    PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
                await pipe.WaitForConnectionAsync(lifetime.Token).ConfigureAwait(false);
                using var deadline = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
                deadline.CancelAfter(TimeSpan.FromSeconds(2));
                await pipe.WriteAsync(BitConverter.GetBytes(Environment.ProcessId), deadline.Token).ConfigureAwait(false);
                var command = new byte[1];
                await pipe.ReadExactlyAsync(command, deadline.Token).ConfigureAwait(false);
                if (command[0] == 2)
                {
                    if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid)) continue;
                    CheckPeer(pid);
                    await pipe.WriteAsync(new byte[] { 3 }, deadline.Token).ConfigureAwait(false);
                    var request = await Wire.ReadAsync<LocalCommand>(pipe, deadline.Token).ConfigureAwait(false);
                    request.Validate();
                    deadline.CancelAfter(TimeSpan.FromSeconds(request.TimeoutSeconds));
                    var reply = await local(request, deadline.Token).WaitAsync(deadline.Token).ConfigureAwait(false);
                    await Wire.WriteAsync(pipe, reply, deadline.Token).ConfigureAwait(false);
                    continue;
                }
                if (command[0] == 1) activate();
                await pipe.WriteAsync(command, deadline.Token).ConfigureAwait(false);
            }
            catch (Exception ex) when (ex is IOException or OperationCanceledException or UnauthorizedAccessException
                or InvalidDataException or System.Text.Json.JsonException or ArgumentException or InvalidOperationException or System.ComponentModel.Win32Exception)
            {
                if (lifetime.IsCancellationRequested) return;
                // A disconnected or stalled duplicate must not disable later activation.
                await Task.Delay(100).ConfigureAwait(false);
            }
        }
    }

    public void Dispose()
    {
        lifetime.Cancel();
        listener?.GetAwaiter().GetResult();
        lifetime.Dispose();
        if (ownsMutex) mutex.ReleaseMutex();
        mutex.Dispose();
    }

    [DllImport("user32.dll")]
    private static extern bool AllowSetForegroundWindow(int processId);
#endif
}
