using System.Globalization;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private const int VisibleConnectionErrors = 2;
    private static readonly Color ConnectionRouteAccent = Color.FromArgb(0, 117, 127);
    private readonly Forms.TableLayoutPanel connectionHistory = ConnectionStack("connectionHistory");
    private readonly Forms.Label lastSeen = ConnectionLabel("lastSeen", 12);
    private readonly Forms.Label lastConnection = ConnectionLabel("lastConnection", 12);
    private readonly Forms.Label currentRoute = ConnectionLabel("currentRoute", 12);
    private readonly Forms.Label currentRouteLabel = ConnectionLabel("currentRouteLabel", 12);
    private readonly WorkspaceButton connectionErrorsToggle = ConnectionDisclosure("connectionErrorsToggle", "ConnectionRecentErrors");
    private readonly Forms.TableLayoutPanel connectionErrorsContent = ConnectionStack("connectionErrorsContent");
    private readonly Forms.Label noConnectionErrors = ConnectionLabel("noConnectionErrors", 12);
    private readonly (Forms.TableLayoutPanel Layout, Forms.Label Message, Forms.Label Age)[] connectionErrorRows = new (Forms.TableLayoutPanel, Forms.Label, Forms.Label)[VisibleConnectionErrors];
    private Forms.TableLayoutPanel connectionDetails = null!;
    private ConnectionHistoryTarget? connectionHistoryTarget;
    private IncidentReport[] connectionErrors = [];
    private int loadedConnectionErrorRevision = -1;
    private DateTimeOffset errorsReviewedAt;

    private Forms.Control BuildConnectionDetails()
    {
        connectionDetails = ConnectionStack("connectionDetails");
        ConnectionRow(connectionDetails, ConnectionRule());
        connectionHistory.Padding = new(0, 5, 0, 0);
        void AddHistory(Forms.Label label, Forms.Label value)
        {
            label.ForeColor = value.ForeColor = PrimaryText;
            value.TextAlign = ContentAlignment.TopRight;
            ConnectionRow(connectionHistory, ConnectionDetailLine(label, value), 16);
        }
        AddHistory(ConnectionLabel("lastSeenLabel", 12).WithText(() => UiText.Get("ConnectionLastSeen")), lastSeen);
        AddHistory(ConnectionLabel("lastConnectionLabel", 12).WithText(() => UiText.Get("ConnectionLastSuccess")), lastConnection);
        AddHistory(currentRouteLabel, currentRoute);
        ConnectionRow(connectionHistory, ConnectionRule(), 22);
        ConnectionRow(connectionDetails, connectionHistory);
        ConnectionRow(connectionDetails, connectionErrorsToggle);
        connectionErrorsToggle.Click += (_, _) =>
        {
            errorsReviewedAt = DateTimeOffset.UtcNow;
            ToggleDisclosure(connectionErrorsToggle, connectionErrorsContent);
        };
        connectionErrorsContent.Visible = false;
        connectionErrorsContent.Padding = new(0, 0, 0, 16);
        ConnectionRow(connectionDetails, connectionErrorsContent);
        noConnectionErrors.WithText(() => UiText.Get("ConnectionNoRecentErrors"));
        ConnectionRow(connectionErrorsContent, noConnectionErrors, 4);
        for (int i = 0; i < connectionErrorRows.Length; i++)
        {
            var message = ConnectionLabel($"connectionError{i}", 12.5f);
            message.ForeColor = PrimaryText;
            var age = ConnectionLabel($"connectionErrorAge{i}", 11.5f);
            age.TextAlign = ContentAlignment.TopRight;
            var row = ConnectionDetailLine(message, age, 90);
            row.Visible = false;
            connectionErrorRows[i] = (row, message, age);
            ConnectionRow(connectionErrorsContent, row, i == 0 ? 4 : 14);
        }
        return connectionDetails;
    }

    private static Forms.TableLayoutPanel ConnectionDetailLine(Forms.Label label, Forms.Label value, int valueWidth = 0)
    {
        var row = new ConnectionLayoutPanel
        {
            ColumnCount = 2, RowCount = 1, AutoSize = true, AutoSizeMode = Forms.AutoSizeMode.GrowAndShrink,
            Dock = Forms.DockStyle.Top, Margin = Forms.Padding.Empty,
            ColumnStyles = { new(Forms.SizeType.Percent, 100), valueWidth == 0 ?
                new(Forms.SizeType.Percent, 100) : new(Forms.SizeType.Absolute, valueWidth) },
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
        fleet.TryGetValue(fingerprint.Length > 0 ? fingerprint : address, out var device);
        string route = supportSession && heartbeatHealthy && !clientUpdateBusy && !terminating && client != null
            ? liveStream != null && liveFrameFresh ? client.ScreenRoute : client.HeartbeatRouteName
            : "";
        currentRouteLabel.SetText(UiText.Get(route.Length > 0 ? "ConnectionCurrentRoute" : "ConnectionLastRoute"));
        currentRoute.SetText(ConnectionRouteText(route.Length > 0 ? route : device?.LastRoute ?? ""));
        lastSeen.SetText(device?.LastSeenUtc is { } seen ? ConnectionErrorAge(seen) : "");
        lastConnection.SetText(device?.LastConnectionUtc is { } connected ? ConnectionTime(connected) : "");
        lastSeen.Parent!.Visible = lastSeen.Text.Length != 0;
        lastConnection.Parent!.Visible = lastConnection.Text.Length != 0;
        currentRoute.Parent!.Visible = currentRoute.Text != "—";
        connectionHistory.Visible = lastSeen.Text.Length != 0 || lastConnection.Text.Length != 0 || currentRoute.Text != "—";

        int revision = Volatile.Read(ref connectionErrorRevision);
        if (target != connectionHistoryTarget || revision != loadedConnectionErrorRevision)
        {
            if (target != connectionHistoryTarget)
            {
                connectionErrors = [];
                if (!StringComparer.OrdinalIgnoreCase.Equals(target?.Key, connectionHistoryTarget?.Key))
                {
                    errorsReviewedAt = DateTimeOffset.UtcNow;
                    connectionErrorsContent.Visible = false;
                    connectionErrorsToggle.Glyph = UiGlyph.Right;
                    connectionErrorsToggle.Invalidate();
                }
            }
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
        if (reports.Any(report => report.LastSeen > errorsReviewedAt &&
            report.Failure.Name is "synchronization_failed" or "connection_lost" or "stream_failed"))
        {
            connectionErrorsContent.Visible = true;
            connectionErrorsToggle.Glyph = UiGlyph.Down;
            connectionErrorsToggle.Invalidate();
        }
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

    private static string ConnectionTime(DateTimeOffset at)
    {
        var local = at.ToLocalTime();
        if (local.Date == DateTime.Today.AddDays(-1))
            return UiText.Format(UiText.Get("ConnectionYesterday"), local.ToString("t"));
        return local.ToString(local.Date == DateTime.Today ? "t" : "g");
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
        internal string Key => Fingerprint.Length > 0 ? Fingerprint : Address;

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
