using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// A query may be cancelled. Logoff and Restart Manager also send WM_ENDSESSION.
internal sealed class WindowsShutdown : Forms.NativeWindow, IDisposable
{
    internal const byte ShutdownSignal = 2;
    private readonly Action notify;
    internal WindowsShutdown(Action notify)
    {
        this.notify = notify;
        // The console share's notification closes after ten seconds. Keep a
        // non-visible top-level window on its message loop until sharing ends.
        CreateHandle(new Forms.CreateParams());
    }

    internal static bool Confirmed(Forms.Message message) => message.Msg == 0x16 && message.WParam != 0 &&
        (message.LParam.ToInt64() & 0x80000001L) == 0; // ENDSESSION_LOGOFF | ENDSESSION_CLOSEAPP

    protected override void WndProc(ref Forms.Message message)
    {
        if (Confirmed(message) && SignedOutDesktop.SessionEnding) notify();
        base.WndProc(ref message);
    }
    public void Dispose() => DestroyHandle();

    internal static void Notify(AgentServer? agent)
    {
        if (agent?.PowerRestartArmed == true) return;
        if (agent == null || agent.IsServiceDesktop)
        {
            // Even when a desktop has no local grant, Session 0 can have a viewer.
            using var timeout = new CancellationTokenSource(300);
            var ct = timeout.Token;
            try
            {
                Task.Run(async () =>
                {
                    await using var pipe = await SupportPlatform.OpenBrokerPipeAsync(ct, startIfStopped: false);
                    await Wire.WriteAsync(pipe, new Request(Guid.NewGuid().ToString(), "", "unattended.shutdown", Json.Element(new { })), ct);
                    await Wire.ReadAsync<Reply>(pipe, ct);
                }, ct).Wait(ct);
            }
            catch (Exception ex) when (ex is AggregateException or OperationCanceledException) { }
        }
        agent?.NotifyWindowsShutdown();
    }
}

public sealed partial class AgentServer
{
    internal void NotifyWindowsShutdown()
    {
        if (!Session.Connected || PowerRestartArmed) return;
        streamSender.NotifyShutdown();
    }
}

internal sealed partial class DesktopStreamSender
{
    private readonly CancellationTokenSource shutdown = new();
    internal CancellationToken Shutdown => shutdown.Token;
    internal readonly TaskCompletionSource ShutdownSent = new(TaskCreationOptions.RunContinuationsAsynchronously);

    internal void NotifyShutdown()
    {
        shutdown.Cancel();
        WakeCapture();
        ShutdownSent.Task.Wait(450); // Best effort, never hold up Windows for a dead link.
    }

    // The existing writer finishes its current packet first. A concurrent write
    // in the Windows callback could corrupt the stream or block behind a viewer ACK.
    internal async Task SendShutdownAsync(Stream network, CancellationToken ct)
    {
        await ReceiverWire.WriteStreamPacketAsync(network, new(StreamPacketKind.Control, -1, DateTimeOffset.UtcNow, 0,
            """{"type":"session_ended","error":"device_shutting_down","shuttingDown":true}"""u8.ToArray()), ct);
        ShutdownSent.TrySetResult();
    }
}
