using System.Net.Sockets;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private IncidentLog diagnostics = null!;
    private DateTimeOffset lastDiagnosticSample, lastPresentedAt;
    private bool diagnosticRunStarted;
    private int connectionErrorRevision;

    private SupportDiagnosticContext DiagnosticContext() => new(
        client?.Connection.Host ?? (pairingBusy ? selectedPeer?.Host ?? host.Text.Trim() : Environment.MachineName),
        supportSession || pairingBusy ? "controller" : "agent",
        typeof(MainForm).Assembly.GetName().Version?.ToString() ?? "", sessionGeneration.ToString(), client?.ActiveRoute ?? "",
        supportSession && heartbeatHealthy, liveFrameFresh, inputState.Enabled, inputState.Suspended,
        screen.ContainsFocus && ContainsFocus,
        lastPresentedAt == default ? null : Math.Max(0, (DateTimeOffset.UtcNow - lastPresentedAt).TotalMilliseconds),
        client?.ScreenRoute ?? "", client?.ScreenTransportId ?? "", client?.HeartbeatTransportId ?? "",
        client?.Connection.Fingerprint ?? (pairingBusy ? selectedPeer?.Fingerprint ?? "" : ""), client?.SignInDesktopInput == true);

    private static bool IsConnectionError(string name) =>
        name is "route_failed" or "synchronization_failed" or "connection_lost" or "stream_interrupted" or "stream_failed";

    private void RecordRouteFailure(RemoteClient source, string route, Exception exception)
    {
        if (!ReferenceEquals(client, source) || terminating || quitting) return;
        var target = source.Connection;
        var context = new SupportDiagnosticContext(target.Host, "controller", typeof(MainForm).Assembly.GetName().Version?.ToString() ?? "",
            sessionGeneration.ToString(), Route: route, PeerFingerprint: target.Fingerprint, SigningIn: source.SignInDesktopInput);
        _ = Task.Run(() => RecordConnectionError("route_failed", context, exception));
    }

    private void RecordConnectionError(string name, SupportDiagnosticContext context, Exception? exception)
    {
        string? code = (exception as RemoteOperationException)?.Code;
        if (exception is OperationCanceledException or TimeoutException or SocketException { SocketErrorCode: SocketError.TimedOut } ||
            exception?.InnerException is SocketException { SocketErrorCode: SocketError.TimedOut })
            code = "timeout";
        diagnostics.Record(name, context with { Role = "controller" }, code, exception, incident: true);
        Interlocked.Increment(ref connectionErrorRevision);
    }

    private void RecordIncident(string name, Exception exception)
    {
        if (terminating || quitting || (clientUpdateBusy || powerBusy) && name is "connection_lost" or "stream_interrupted" or "input_failed" or "clipboard_interrupted") return;
        var context = DiagnosticContext();
        if (IsConnectionError(name)) RecordConnectionError(name, context, exception);
        else diagnostics.Record(name, context, (exception as RemoteOperationException)?.Code, exception, incident: true);
    }

    private void SampleDiagnostics()
    {
        if (!diagnosticRunStarted || (!supportSession && !pairingBusy && agent?.Paired != true) ||
            DateTimeOffset.UtcNow - lastDiagnosticSample < TimeSpan.FromSeconds(5)) return;
        lastDiagnosticSample = DateTimeOffset.UtcNow;
        diagnostics.Record("support_state", DiagnosticContext());
    }
}
