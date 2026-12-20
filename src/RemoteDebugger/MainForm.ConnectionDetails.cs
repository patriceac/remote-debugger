using System.Globalization;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private const int VisibleConnectionErrors = 2;
    private static readonly Color ConnectionRouteAccent = Color.FromArgb(0, 117, 127);
    private readonly Forms.Label currentRoute = ConnectionLabel("currentRoute", 15, bold: true);
    private readonly Forms.Label noConnectionErrors = ConnectionLabel("noConnectionErrors", 12);
    private readonly (Forms.TableLayoutPanel Layout, Forms.Label Message, Forms.Label Age)[] connectionErrorRows = new (Forms.TableLayoutPanel, Forms.Label, Forms.Label)[VisibleConnectionErrors];
    private Forms.TableLayoutPanel connectionDetails = null!;
    private ConnectionHistoryTarget? connectionHistoryTarget;
    private IncidentReport[] connectionErrors = [];
    private int loadedConnectionErrorRevision = -1;

    private Forms.Control BuildConnectionDetails()
    {
        connectionDetails = ConnectionStack("connectionDetails");
        currentRoute.TextAlign = ContentAlignment.TopRight;
        currentRoute.ForeColor = ConnectionRouteAccent;
        var routeCaption = ConnectionLabel("currentRouteLabel", 14.5f).WithText(() => UiText.Get("ConnectionCurrentRoute"));
        routeCaption.ForeColor = PrimaryText;
        ConnectionRow(connectionDetails, ConnectionDetailLine(routeCaption, currentRoute, 116));
        ConnectionRow(connectionDetails, ConnectionRule(), 17);
        ConnectionRow(connectionDetails, ConnectionLabel("recentConnectionErrors", 18, bold: true)
            .WithText(() => UiText.Get("ConnectionRecentErrors")), 20);
        noConnectionErrors.WithText(() => UiText.Get("ConnectionNoRecentErrors"));
        ConnectionRow(connectionDetails, noConnectionErrors, 14);
        for (int i = 0; i < connectionErrorRows.Length; i++)
        {
            var message = ConnectionLabel($"connectionError{i}", 12.5f);
            message.ForeColor = PrimaryText;
            var age = ConnectionLabel($"connectionErrorAge{i}", 11.5f);
            age.TextAlign = ContentAlignment.TopRight;
            var row = ConnectionDetailLine(message, age, 90);
            row.Visible = false;
            connectionErrorRows[i] = (row, message, age);
            ConnectionRow(connectionDetails, row, i == 0 ? 17 : 21);
        }
        return connectionDetails;
    }

    private static Forms.TableLayoutPanel ConnectionDetailLine(Forms.Label label, Forms.Label value, int valueWidth)
    {
        var row = new ConnectionLayoutPanel
        {
            ColumnCount = 2, RowCount = 1, AutoSize = true, AutoSizeMode = Forms.AutoSizeMode.GrowAndShrink,
            Dock = Forms.DockStyle.Top, Margin = Forms.Padding.Empty,
            ColumnStyles = { new(Forms.SizeType.Percent, 100), new(Forms.SizeType.Absolute, valueWidth) },
            RowStyles = { new(Forms.SizeType.AutoSize) }
        };
        label.Margin = new(0, 0, 8, 0);
        row.Controls.Add(label, 0, 0); row.Controls.Add(value, 1, 0);
        return row;
    }

    private void RefreshConnectionDetails()
    {
        if (!OnConnectionPage || connectionDetails == null) return;
        var active = supportSession || pairingBusy ? client?.Connection : null;
        string address = active?.Host ?? selectedPeer?.Host ?? (PrivateInternet ? "" : host.Text.Trim());
        string fingerprint = active?.Fingerprint ?? selectedPeer?.Fingerprint ?? "";
        string alias = selectedPeer == null ? "" : address == selectedPeer.Host ? selectedPeer.SupportId : selectedPeer.Host;
        var target = address.Length > 0 || fingerprint.Length > 0 ? new ConnectionHistoryTarget(fingerprint, address, alias) : null;
        bool updating = synchronizingAgent || clientUpdateBusy || SelectedFleetUpdate != null;
        connectionDetails.Visible = target != null && !updating;
        string route = supportSession && heartbeatHealthy && !clientUpdateBusy && !terminating && client != null
            ? liveStream != null && liveFrameFresh ? client.ScreenRoute : client.HeartbeatRouteName
            : "";
        currentRoute.SetText(ConnectionRouteText(route));

        int revision = Volatile.Read(ref connectionErrorRevision);
        if (target != connectionHistoryTarget || revision != loadedConnectionErrorRevision)
        {
            if (target != connectionHistoryTarget) connectionErrors = [];
            connectionHistoryTarget = target;
            loadedConnectionErrorRevision = revision;
            if (target != null) _ = LoadConnectionErrorsAsync(target, revision);
        }
        RenderConnectionErrors();
    }

    private async Task LoadConnectionErrorsAsync(ConnectionHistoryTarget target, int revision)
    {
        IncidentReport[] reports;
        try
        {
            reports = await Task.Run(() => diagnostics.ReadMatching(
                failure => IsConnectionError(failure.Name) && target.Matches(failure.Context), VisibleConnectionErrors));
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException)
        {
            return;
        }
        if (IsDisposed || target != connectionHistoryTarget || revision != loadedConnectionErrorRevision) return;
        connectionErrors = reports;
        RenderConnectionErrors();
    }

    private void RenderConnectionErrors()
    {
        noConnectionErrors.Visible = connectionErrors.Length == 0;
        for (int i = 0; i < connectionErrorRows.Length; i++)
        {
            var (row, message, age) = connectionErrorRows[i];
            if (i < connectionErrors.Length)
            {
                var error = connectionErrors[i];
                message.SetText(ConnectionErrorText(error.Failure));
                age.SetText(ConnectionErrorAge(error.LastSeen));
            }
            row.Visible = i < connectionErrors.Length;
        }
    }

    private static string ConnectionRouteText(string route) => route switch
    {
        "Direct LAN" => UiText.Get("ConnectionDirectLan"),
        "Direct WAN" => UiText.Get("ConnectionDirectWan"),
        "Relay" => UiText.Get("ConnectionRelay"),
        _ => "—"
    };

    private static string ConnectionErrorText(DiagnosticEvent error)
    {
        if (error.Name == "route_failed")
            return UiText.Format(UiText.Get(error.ErrorCode == "timeout" ? "ConnectionRouteTimeout" : "ConnectionRouteFailure"),
                ConnectionRouteText(error.Context.Route));
        return UiText.Get(error.ErrorCode switch
        {
            "access_denied" => "ConnectionAccessDenied",
            "session_ended" => "ConnectionSessionEnded",
            "session_busy" => "DeviceInUse",
            _ when error.Name == "synchronization_failed" => error.ErrorCode == "timeout" ? "ConnectionNoReply" : "ConnectionRetryHelp",
            _ when error.Context.SigningIn => "ConnectionSignInInterrupted",
            _ when error.Name is "stream_interrupted" or "stream_failed" => "ConnectionScreenInterrupted",
            _ => "ConnectionSessionInterrupted"
        });
    }

    private static string ConnectionErrorAge(DateTimeOffset at)
    {
        var elapsed = DateTimeOffset.UtcNow - at;
        if (elapsed < TimeSpan.FromMinutes(1)) return UiText.Get("ConnectionJustNow");
        if (elapsed < TimeSpan.FromHours(1)) return UiText.Format(UiText.Get("ConnectionMinutesAgo"), elapsed.Minutes);
        if (elapsed < TimeSpan.FromDays(1)) return UiText.Format(UiText.Get("ConnectionHoursAgo"), (int)elapsed.TotalHours);
        return at.ToLocalTime().ToString("d", CultureInfo.CurrentUICulture);
    }

    internal sealed record ConnectionHistoryTarget(string Fingerprint, string Address, string Alias)
    {
        internal bool Matches(SupportDiagnosticContext context)
        {
            if (context.Role != "controller") return false;
            if (!string.IsNullOrEmpty(context.PeerFingerprint))
                return string.Equals(context.PeerFingerprint, Fingerprint, StringComparison.OrdinalIgnoreCase);
            return !string.IsNullOrEmpty(context.Machine) && (string.Equals(context.Machine, Address, StringComparison.OrdinalIgnoreCase) ||
                string.Equals(context.Machine, Alias, StringComparison.OrdinalIgnoreCase));
        }
    }
}
