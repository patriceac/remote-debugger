#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;
using Wire = RemoteDebugger.NativeRpc;
#else
using System.IO.Pipes;
using System.Security.Cryptography;
using System.Security.Principal;
#endif
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Separate from the support broker. The only possible action is a check of the
// existing signed feed, authorized for the updater enrolled on this PC.
internal static class MachineUpdateCheck
{
#if RD_NATIVE_DESKTOP
    private delegate int Verify(int pid);
    private delegate int Prove(nint nonce, int length, nint output, int capacity);
    private delegate int Receive(nint body, int length);
    private delegate int Client(SafeWaitHandle stop, byte[] binary, int length, Verify verify, Prove prove, Receive receive);

    // Rust owns the local pipe. Only the authenticated controller stream and
    // the shared SCM attestation remain with the signed receiver.
    internal static Task<JsonElement> RequestAsync(Stream controller, Request request, CancellationToken ct) => Task.Run(() =>
    {
        var client = NativeFrames.Export<Client>("rd_update_check_request");
        byte[] binary = Encoding.UTF8.GetBytes(request.BinarySha256 ?? "");
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        Exception? failure = null;
        Reply? result = null;
        int VerifyServer(int pid)
        {
            try
            {
                deadline.CancelAfter(TimeSpan.FromSeconds(10));
                ServiceProcessIdentity.VerifyRunningService(pid);
                return 1;
            }
            catch (Exception ex) { failure = ex; return 0; }
        }
        int Relay(nint nonce, int length, nint output, int capacity)
        {
            try
            {
                string checkNonce = Marshal.PtrToStringUTF8(nonce, length)!;
                Wire.WriteAsync(controller, Reply.Success(request.Id, new { checkNonce }), deadline.Token).GetAwaiter().GetResult();
                string proof = Wire.ReadAsync<string>(controller, deadline.Token).GetAwaiter().GetResult();
                if (proof.Length > capacity) return 0;
                byte[] bytes = Encoding.UTF8.GetBytes(proof);
                if (bytes.Length > capacity) return 0;
                Marshal.Copy(bytes, 0, output, bytes.Length);
                return bytes.Length;
            }
            catch (Exception ex) { failure = ex; return 0; }
        }
        unsafe int Accept(nint body, int length)
        {
            try
            {
                result = JsonSerializer.Deserialize<Reply>(new ReadOnlySpan<byte>((void*)body, length), Json.Options);
                return result == null ? 0 : 1;
            }
            catch (Exception ex) { failure = ex; return 0; }
        }
        int status = client(deadline.Token.WaitHandle.SafeWaitHandle, binary, binary.Length, VerifyServer, Relay, Accept);
        ct.ThrowIfCancellationRequested();
        if (deadline.IsCancellationRequested || status == -2) throw new TimeoutException("Update check timed out.");
        if (failure != null) System.Runtime.ExceptionServices.ExceptionDispatchInfo.Throw(failure);
        if (status == -3) throw new InvalidDataException("Mismatched update check.");
        if (status != 1 || result == null) throw new IOException("Update check unavailable.");
        return RemoteClient.Require(result);
    }, ct);
#else
    private const string Pipe = "RemoteDebugger.UpdateCheck.v1";

    internal static async Task<JsonElement> RequestAsync(Stream controller, Request request, CancellationToken ct)
    {
        using var pipe = new NamedPipeClientStream(".", Pipe, PipeDirection.InOut, PipeOptions.Asynchronous,
            TokenImpersonationLevel.Identification);
        await pipe.ConnectAsync(3000, ct);
        SupportPipeIdentity.VerifyServer(pipe);
        string checkNonce = await Wire.ReadAsync<string>(pipe, ct);
        await Wire.WriteAsync(controller, Reply.Success(request.Id, new { checkNonce }), ct);
        string proof = await Wire.ReadAsync<string>(controller, ct);
        await Wire.WriteAsync(pipe, new { proof, binary = request.BinarySha256 }, ct);
        var result = await Wire.ReadAsync<Reply>(pipe, ct);
        if (result.Id != checkNonce) throw new InvalidDataException("Mismatched update check.");
        return RemoteClient.Require(result);
    }

    internal static async Task ListenAsync(CancellationToken ct)
    {
        var interactive = new SecurityIdentifier(WellKnownSidType.InteractiveSid, null);
        var security = SupportPipeSecurity.Create(interactive.Value);
        while (!ct.IsCancellationRequested)
        {
            try
            {
                using var pipe = NamedPipeServerStreamAcl.Create(Pipe, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
                    PipeOptions.Asynchronous | PipeOptions.FirstPipeInstance, 0, 0, security);
                await pipe.WaitForConnectionAsync(ct);
                using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
                deadline.CancelAfter(TimeSpan.FromSeconds(10));
                var token = deadline.Token;
                if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid)) continue;
                var client = ProcessIdentity.Capture(checked((int)pid));
                if (client.SessionId <= 0 || !string.Equals(client.ExecutablePath, SupportPlatformPaths.ApplicationExecutable,
                    StringComparison.OrdinalIgnoreCase) || InteractiveProcessLauncher.ConsoleSession() != (client.SessionId, client.UserSid)) continue;
                string nonce = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
                await Wire.WriteAsync(pipe, nonce, token);
                var response = await Wire.ReadAsync<JsonElement>(pipe, token);
                Reply reply;
                try
                {
                    UpdateAdminProof.Verify(response.Str("proof"), nonce, File.ReadAllText(WindowsFeed.Enrolled),
                        "updater.checkNow", response.Str("binary"));
                    if (ProcessIdentity.Capture(client.ProcessId) != client ||
                        InteractiveProcessLauncher.ConsoleSession() != (client.SessionId, client.UserSid)) continue;
                    token.ThrowIfCancellationRequested();
                    reply = Reply.Success(nonce, SupportInstaller.CheckForUpdatesNow());
                }
                catch (InvalidOperationException ex) { reply = Reply.Failure(nonce, "update_unavailable", ex.Message); }
                await Wire.WriteAsync(pipe, reply, token);
            }
            catch (Exception ex) when (!ct.IsCancellationRequested)
            {
                System.Diagnostics.Trace.WriteLine("Update check unavailable: " + ex.GetType().Name);
                await Task.Delay(500, ct);
            }
        }
    }
#endif
}
