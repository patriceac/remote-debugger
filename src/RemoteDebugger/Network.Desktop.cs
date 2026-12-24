using System.Buffers;
using System.IO.Pipes;
using System.Security.Principal;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private readonly DesktopTransport? desktopTransport;
    internal bool UsesDesktopTransport => desktopTransport != null;

    // The desktop process owns support operations after sign-in. The service
    // attests both pipe endpoints, while the old process keeps the network TLS.
    internal static NamedPipeServerStream CreateDesktopPipe(DesktopTransport transport)
    {
        var security = SupportPipeSecurity.Create(transport.DesktopProcess.UserSid);
        security.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(transport.DesktopProcess.UserSid),
            PipeAccessRights.CreateNewInstance, System.Security.AccessControl.AccessControlType.Allow));
        return NamedPipeServerStreamAcl.Create(transport.Name, PipeDirection.InOut, NamedPipeServerStream.MaxAllowedServerInstances,
            PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 0, 0, security);
    }

    private async Task AcceptDesktopAsync(DesktopTransport transport)
    {
        try
        {
            while (!stop.IsCancellationRequested)
            {
                var pipe = CreateDesktopPipe(transport);
                try { await pipe.WaitForConnectionAsync(stop.Token); }
                catch { pipe.Dispose(); throw; }
                if (!slots.Wait(0)) { pipe.Dispose(); continue; }
                _ = ServeDesktopAsync(pipe, transport);
            }
        }
        catch (OperationCanceledException) when (stop.IsCancellationRequested) { }
        catch (Exception ex)
        {
            Status?.Invoke("Desktop support channel unavailable: " + ex.GetType().Name);
            await TerminateAsync();
        }
    }

    internal static async Task VerifyDesktopClientAsync(NamedPipeServerStream pipe, DesktopTransport transport, CancellationToken ct)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(5));
        if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid) || pid != transport.NetworkProcessId ||
            !Safety.Equal(await Wire.ReadAsync<string>(pipe, deadline.Token), transport.Proof))
            throw new UnauthorizedAccessException("Unverified desktop transport.");
    }

    private async Task ServeDesktopAsync(NamedPipeServerStream pipe, DesktopTransport transport)
    {
        using (pipe)
        {
            try
            {
                await VerifyDesktopClientAsync(pipe, transport, stop.Token);
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or OperationCanceledException or System.Text.Json.JsonException)
            {
                slots.Release();
                return;
            }
            await ServeAsync(pipe, localDesktop: true);
        }
    }

    private static async Task<NamedPipeClientStream> OpenDesktopAsync(CancellationToken ct)
    {
        DesktopTransport? transport;
        while ((transport = UnattendedSupport.Desktop) == null) await Task.Delay(100, ct);
        return await OpenDesktopAsync(transport, ct);
    }

    private static async Task<NamedPipeClientStream> OpenDesktopAsync(DesktopTransport transport, CancellationToken ct)
    {
        var pipe = new NamedPipeClientStream(".", transport.Name, PipeDirection.InOut, PipeOptions.Asynchronous, TokenImpersonationLevel.Identification);
        try
        {
            await pipe.ConnectAsync(ct);
            if (!SupportPipeIdentity.GetNamedPipeServerProcessId(pipe.SafePipeHandle, out uint pid) ||
                pid != transport.DesktopProcess.ProcessId || ProcessIdentity.Capture((int)pid) != transport.DesktopProcess)
                throw new UnauthorizedAccessException("The desktop pipe does not belong to the registered agent.");
            await Wire.WriteAsync(pipe, transport.Proof, ct);
            return pipe;
        }
        catch { pipe.Dispose(); throw; }
    }

    private async Task ContinueDesktopScreenAsync(Stream network, Request request, StreamAcknowledgements? acknowledgements, CancellationToken ct)
    {
        if (acknowledgements == null) { await ForwardDesktopAsync(network, request, null, ct); return; }
        await streamSender.SendStreamControlAsync(network, acknowledgements, new { type = "desktop_switching" }, ct);
        Native.ReleaseAllInput();
        await using var desktop = await OpenDesktopAsync(ct);
        await Wire.WriteAsync(desktop, request, ct);
        var start = RemoteClient.Require(await Wire.ReadAsync<Reply>(desktop, ct));
        if (start.Str("type") != "stream_started") throw new InvalidDataException("Missing signed-in desktop negotiation.");
        await streamSender.SendStreamControlAsync(network, acknowledgements, new { type = "stream_geometry", codec = start.Str("codec"),
            geometry = start.GetProperty("geometry"), reason = start.Str("reason"), signedOut = false }, ct);
        await RelayDesktopAsync(network, desktop, ct);
    }

    private static async Task ForwardDesktopAsync(Stream network, Request next, Request? open, CancellationToken ct)
    {
        await using var desktop = await OpenDesktopAsync(ct);
        if (open != null)
        {
            await Wire.WriteAsync(desktop, open, ct);
            RemoteClient.Require(await Wire.ReadAsync<Reply>(desktop, ct));
        }
        await Wire.WriteAsync(desktop, next, ct);
        await RelayDesktopAsync(network, desktop, ct);
    }

    private static async Task RelayDesktopAsync(Stream network, Stream desktop, CancellationToken ct)
    {
        using var lifetime = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var outbound = PumpAsync(network, desktop, lifetime.Token);
        var inbound = PumpAsync(desktop, network, lifetime.Token);
        var completed = await Task.WhenAny(outbound, inbound);
        lifetime.Cancel();
        try { await Task.WhenAll(inbound, outbound); }
        catch (OperationCanceledException) when (completed.IsCompletedSuccessfully && !ct.IsCancellationRequested) { }
    }

    private static async Task PumpAsync(Stream source, Stream destination, CancellationToken ct)
    {
        byte[] buffer = ArrayPool<byte>.Shared.Rent(65536);
        try
        {
            while (await source.ReadAsync(buffer.AsMemory(), ct) is var count && count > 0)
            {
                await destination.WriteAsync(buffer.AsMemory(0, count), ct);
                await destination.FlushAsync(ct);
            }
        }
        finally { ArrayPool<byte>.Shared.Return(buffer, clearArray: true); }
    }
}
