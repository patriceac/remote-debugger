using System.IO.Pipes;
#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;
#else
using System.Security.Cryptography;
#endif
using System.Security.Principal;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Separate from the support broker. The only possible action is a check of the
// existing signed feed, authorized for the updater enrolled on this PC.
internal static class MachineUpdateCheck
{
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

#if RD_NATIVE_DESKTOP
    private unsafe delegate int Trigger(byte* message, int capacity);
    private delegate int Listen(byte[] security, SafeWaitHandle stop,
        [MarshalAs(UnmanagedType.LPWStr)] string application, int length, byte[] authority, int size, Trigger trigger);

    // Both broker routes use the same installed-updater readiness and SCM checks.
    private static unsafe int CheckNow(byte* message, int capacity)
    {
        try { SupportInstaller.CheckForUpdatesNow(); return 0; }
        catch (InvalidOperationException ex)
        {
            if (ex.Message.Length == 0 || Encoding.UTF8.GetByteCount(ex.Message) > capacity) return -1;
            return Encoding.UTF8.GetBytes(ex.Message, new Span<byte>(message, capacity));
        }
        catch (Exception ex)
        {
            System.Diagnostics.Trace.WriteLine("Update check unavailable: " + ex.GetType().Name);
            return -1;
        }
    }

    internal static unsafe Task ListenAsync(CancellationToken ct) => Task.Factory.StartNew(() =>
    {
        var interactive = new SecurityIdentifier(WellKnownSidType.InteractiveSid, null);
        var security = SupportPipeSecurity.Create(interactive.Value).GetSecurityDescriptorBinaryForm();
        var listen = Marshal.GetDelegateForFunctionPointer<Listen>(
            NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_update_check_listen"));
        var application = SupportPlatformPaths.ApplicationExecutable;
        var authority = Convert.FromBase64String(UpdateAdminProof.TrustedPublicKey);
        int error = listen(security, ct.WaitHandle.SafeWaitHandle, application, application.Length,
            authority, authority.Length, CheckNow);
        if (error != 0) throw new System.ComponentModel.Win32Exception(error);
    }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
#else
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
