using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    internal static bool WaitingForSignInFrame(bool signingIn, bool fresh, TimeSpan elapsed) =>
        signingIn && !fresh && elapsed >= TimeSpan.FromSeconds(3);

    internal static bool IsRecoverableStreamFailure(Exception error) =>
        error is IOException or System.Net.Sockets.SocketException or OperationCanceledException or RemoteOperationException { Code: "stream_failed" or "session_changed" };

    private bool streamFailed;
    internal static bool ShouldOfferStreamResume(bool failed, bool running, bool healthySession, bool busy) =>
        failed && !running && healthySession && !busy;

    private bool CanResumeStream => ShouldOfferStreamResume(streamFailed, liveStream != null,
        supportSession && client != null && heartbeatHealthy, clientUpdateBusy || powerBusy || terminating || quitting);

    private void RefreshStreamResume()
    {
        bool show = CanResumeStream;
        if (show && !resumeStreamButton.Visible)
        {
            ClearReconnectWarning();
            streamOverlay.SetText(() => UiText.Get("ConnectionScreenInterrupted"));
            streamOverlay.Visible = true;
        }
        resumeStreamButton.Visible = show;
    }

    private void CenterStreamOverlay(object? sender, EventArgs e)
    {
        int gap = HeaderPixels(8);
        int height = streamOverlay.Height + (resumeStreamButton.Visible ? gap + resumeStreamButton.Height : 0);
        int LeftOf(Forms.Control control) => Math.Max(0, (screen.Width - control.Width) / 2);
        streamOverlay.Location = new(LeftOf(streamOverlay), Math.Max(0, (screenSurface.Height - height) / 2));
        resumeStreamButton.Location = new(LeftOf(resumeStreamButton), streamOverlay.Bottom + gap);
    }

    private RemoteKeyboardCapture? keyboardCapture;
    private readonly Forms.Panel economyHost = new() { AutoSize = true, Margin = Forms.Padding.Empty };
    private readonly Forms.Button secureAttention = Button(() => "Ctrl+Alt+Del", "secureAttention", 116);
    private readonly Forms.Button fullScreenButton = Button(() => UiText.FullScreen, "fullScreen", 124);
    private readonly Forms.Button exitFullScreen = Button(() => UiText.ExitFullScreen, "exitFullScreen", 190);
    private readonly Forms.Button fullScreenEndSupport = Button(() => UiText.EndSupport, "fullScreenEndSupport", 160, destructive: true);
    private readonly RouteStatusLabel fullScreenStatus = new() { Name = "fullScreenStatus", Dock = Forms.DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft, ForeColor = SecondaryText };
    private readonly ResourceMiniCharts headerCharts = new() { Name = "resourceMiniCharts", Visible = false, ForeColor = Color.FromArgb(15, 35, 64), BackColor = Surface, Font = new Font("Segoe UI", 9.5F), Margin = Forms.Padding.Empty };
    private readonly ResourceMiniCharts fullScreenCharts = new() { Name = "fullScreenResourceCharts", Width = 264, Height = 34, ForeColor = PrimaryText, Anchor = Forms.AnchorStyles.Left };
    private readonly Forms.Timer resourceRefreshTimer = new() { Interval = 5000 };
    private bool economyPreferred = true, updatingEconomy, loadingViewerPreferences;
    private string viewerFingerprint = "";
    private string remoteDeviceName = "";
    private BitmapLease? displayedFrame;
    private (long Sequence, DateTimeOffset Source)? pendingPaint;
    private long lastStreamStatistics;

    private void ShowFrame(BitmapLease image, DecodedStreamFrame? frame = null)
    {
        var previous = displayedFrame;
        if (frame == null) viewerHandoff = null;
        else viewerHandoff?.Queue(frame.DesktopGeneration, frame.TransitionSource != null);
        if (WanLatency.Enabled) pendingPaint = frame == null ? null : (frame.Sequence, frame.CapturedUtc);
        chatSignedOutFrame = frame?.SignedOut == true;
        chatFrameNumber++;
        displayedFrame = image; screen.Image = image.Image;
        previous?.Dispose(); screen.Invalidate();
    }

    private void ClearDisplayedFrame()
    { screen.Image = null; displayedFrame?.Dispose(); displayedFrame = null; }

    private void UpdateStreamStatistics(int bytes, double captureEncodeMs)
    {
        if (liveStream == null || streamStartedUtc is not { } started) return;
        streamFrames++; streamBytes += bytes;
        if (streamFrames != 1 && System.Diagnostics.Stopwatch.GetElapsedTime(lastStreamStatistics).TotalMilliseconds < 250) return;
        lastStreamStatistics = System.Diagnostics.Stopwatch.GetTimestamp();
        double seconds = Math.Max(0.001, (DateTimeOffset.UtcNow - started).TotalSeconds);
        streamStatus.SetText(() => StreamStatusWithRoute(UiText.Format(UiText.StreamMetrics, streamCodec, streamFrames / seconds, streamBytes * 8 / seconds / 1_000_000d, captureEncodeMs)));
        SetFooterDetail(() => streamStatus.Text); RefreshFooter();
    }
    private Forms.Panel? fullScreenHost;
    private Forms.TableLayoutPanel? fullScreenToolbar;
    private AutoHideToolbar fullScreenToolbarVisibility = new();
    private readonly Forms.Timer fullScreenToolbarTimer = new() { Interval = 16 };
    private Forms.TableLayoutPanel? viewerHost;
    private Rectangle windowedBounds;
    private Forms.FormWindowState windowedState;
    private readonly ReconnectNotice reconnectNotice = new();
    private Func<string>? reconnectMessage;

    private void DelayReconnectWarning(Func<string> message)
    {
        reconnectMessage = message;
        reconnectNotice.Interrupt(Environment.TickCount64);
        resumeStreamButton.Visible = false;
        streamOverlay.Visible = false;
        RefreshReconnectWarning();
    }

    private void RefreshReconnectWarning()
    {
        if (reconnectMessage != null && reconnectNotice.IsVisible(Environment.TickCount64))
        {
            streamOverlay.SetText(reconnectMessage); streamOverlay.Visible = true;
        }
    }

    private void ClearReconnectWarning() { reconnectNotice.Recover(); reconnectMessage = null; }

    private void InitializeViewer()
    {
        // PictureBox raises Paint after drawing its image. A replaced frame never counts as painted.
        screen.Paint += (_, _) =>
        {
            if (pendingPaint is { } frame && screen.Image != null)
                WanLatency.Frame("paint", frame.Sequence, frame.Source);
            pendingPaint = null;
            if (viewerHandoff is { } handoff &&
                handoff.Painted(handoff.Clock.ElapsedMilliseconds, screen.Image as Bitmap) is { } timing)
            {
                viewerHandoff = null;
                diagnostics.Record("desktop_handoff_painted", DiagnosticContext() with { ViewerTiming = timing });
            }
        };
        fullScreenToolbarTimer.Tick += (_, _) => RefreshFullScreenToolbar();
        resourceRefreshTimer.Tick += async (_, _) => { if (CanRefreshResourcesAutomatically()) await RefreshResourcesAsync(automatic: true); };
        VisibleChanged += (_, _) => RefreshViewerTimers();
        Resize += (_, _) => RefreshViewerTimers();
        keyboardCapture = new(CanSendInput, value => QueueInput(value), ReleaseHeldInputForCurrentSession,
            () => SetFullScreen(fullScreenHost == null),
            () => Forms.Form.ActiveForm == this && (fullScreenHost != null || fullScreenButton.Enabled && rolePages.SelectedIndex == 1 && controllerPages.SelectedIndex == 1),
            DismissChat);
        remoteText.KeyDown += (_, e) =>
        {
            if (e.KeyCode != Forms.Keys.Enter || e.Modifiers != Forms.Keys.None) return;
            e.SuppressKeyPress = true; QueueFocusedText();
        };
        secureAttention.Click += (_, _) =>
        {
            if (!CanSendFocusedInput()) return;
            if (client?.Connection.IsAndroid == true) ShowPhoneNavigation();
            else QueueInput(new { kind = "secureAttention" });
        };
        fullScreenButton.Click += (_, _) => SetFullScreen(true);
        exitFullScreen.Click += (_, _) => SetFullScreen(false);
        fullScreenEndSupport.Click += async (_, _) => await TerminateSupportAsync();
    }

    private void RefreshViewerTimers()
    {
        bool visible = Visible && !trayVisible && WindowState != Forms.FormWindowState.Minimized && !quitting;
        fullScreenToolbarTimer.Enabled = visible && fullScreenHost != null;
        resourceRefreshTimer.Enabled = visible && CanRefreshResourcesAutomatically();
    }

    private void RefreshViewerInput()
    {
        bool poll = liveStream != null && geometry != null && CanSendFocusedInput() && !inputState.Suspended;
        if (cursorTimer.Enabled != poll)
        {
            cursorTimer.Enabled = poll;
            if (!poll) screen.UpdateCursor(null, null);
        }
        if (keyboardCapture == null) return;
        bool viewer = fullScreenHost != null || liveFrameFresh && controllerPages.SelectedIndex == 1 && rolePages.SelectedIndex == 1;
        if (!supportSession || !viewer || quitting || trayVisible || WindowState == Forms.FormWindowState.Minimized || Forms.Form.ActiveForm != this)
        {
            keyboardCapture.Stop();
            return;
        }
        try { keyboardCapture.Start(); keyboardCapture.Refresh(); }
        catch (System.ComponentModel.Win32Exception ex) { inputBlockMessage = ex.Message; inputState.Suspend(); }
    }

    private void RefreshViewerControls()
    {
        RefreshReconnectWarning();
        RefreshStreamResume();
        headerCharts.Visible = supportSession && rolePages.SelectedIndex == 1 && !OnConnectionPage;
        RefreshViewerTimers();
        if (!resourceRefreshTimer.Enabled || lastMeasurementUtc == null || DateTimeOffset.UtcNow - lastMeasurementUtc > TimeSpan.FromSeconds(15))
        { headerCharts.SetStale(); fullScreenCharts.SetStale(); }
        LoadViewerPreferences();
        bool applicable = supportSession && liveStream != null && client?.ScreenRoute == "Relay";
        updatingEconomy = true;
        relayEconomy.Enabled = applicable;
        relayEconomy.Checked = applicable && economyPreferred;
        updatingEconomy = false;
        secureAttention.Enabled = CanSendFocusedInput();
        RefreshChatAccess();
        secureAttention.SetText(() => client?.Connection.IsAndroid == true ? "Phone controls" : "Ctrl+Alt+Del");
        fullScreenButton.Enabled = supportSession && liveFrameFresh;
        string devicePrefix = (remoteDeviceName.Length > 0 ? remoteDeviceName : selectedPeer?.Name ?? client?.Connection.Host ?? "") + " · ";
        fullScreenStatus.RouteTextOffset = devicePrefix.Length;
        fullScreenStatus.Text = devicePrefix + streamStatus.Text;
        if (fullScreenHost != null && !supportSession) SetFullScreen(false);
        RefreshFullScreenToolbar();
    }

    private void ShowPhoneNavigation()
    {
        var menu = new Forms.ContextMenuStrip();
        AppTheme.ConfigureMenu(menu);
        foreach (var (label, action) in new[] { ("Back", "back"), ("Home", "home"), ("Overview", "overview"),
                     ("Notifications", "notifications"), ("Quick settings", "quick_settings") })
            menu.Items.Add(label, null, (_, _) => { if (CanSendFocusedInput()) QueueInput(new { kind = "system", action }); });
        menu.Closed += (_, _) => PostUi(menu.Dispose);
        menu.Show(secureAttention, 0, secureAttention.Height);
    }

    private void RefreshFullScreenToolbar()
    {
        if (fullScreenHost == null || fullScreenToolbar == null) return;
        fullScreenEndSupport.Enabled = terminateSession.Enabled && CanUseControllerWorkspace(supportSession, terminating);
        var pointer = fullScreenHost.PointToClient(Forms.Cursor.Position);
        bool atTopEdge = fullScreenHost.ClientRectangle.Contains(pointer) && pointer.Y < HeaderPixels(3);
        bool overToolbar = fullScreenToolbar.Visible && (fullScreenHost.ClientRectangle.Contains(pointer) && fullScreenToolbar.Bounds.Contains(pointer) || fullScreenToolbar.ContainsFocus);
        long now = Environment.TickCount64;
        fullScreenToolbarVisibility.Update(now, atTopEdge || overToolbar, overToolbar);
        double fraction = fullScreenToolbarVisibility.VisibleFraction(now);
        fullScreenToolbar.Top = (int)Math.Round((fraction - 1) * fullScreenToolbar.Height);
        fullScreenToolbar.Visible = fraction > 0;
        screen.Update();
    }

    private void LoadViewerPreferences()
    {
        string fingerprint = client?.Connection.Fingerprint ?? "";
        if (fingerprint == viewerFingerprint) return;
        viewerFingerprint = fingerprint;
        nextPhoneInputKeepAlive = phoneInteractionUntil = 0;
        remoteDeviceName = "";
        headerCharts.Reset(); fullScreenCharts.Reset();
        var saved = ViewerPreferences.Load(root, fingerprint);
        loadingViewerPreferences = true;
        try { economyPreferred = saved.RelayEconomy; mouseEnabled.Checked = saved.Control; shareClipboard.Checked = saved.Clipboard; }
        finally { loadingViewerPreferences = false; }
    }

    private void SaveViewerPreferences()
    {
        if (loadingViewerPreferences || viewerFingerprint.Length == 0 || client?.Connection.Fingerprint != viewerFingerprint) return;
        try { new ViewerPreferences(mouseEnabled.Checked, shareClipboard.Checked, economyPreferred).Save(root, viewerFingerprint); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { SetFooterDetail(() => ex.Message); }
    }

    private void SetFullScreen(bool enabled)
    {
        if (enabled == (fullScreenHost != null)) return;
        ReleaseHeldInputForCurrentSession();
        SuspendLayout();
        if (enabled)
        {
            windowedState = WindowState;
            windowedBounds = WindowState == Forms.FormWindowState.Normal ? Bounds : RestoreBounds;
            var display = Forms.Screen.FromControl(this).Bounds;
            viewerHost = (Forms.TableLayoutPanel)screenSurface.Parent!;
            fullScreenHost = new Forms.Panel { Name = "fullScreenViewer", Dock = Forms.DockStyle.Fill, BackColor = screen.BackColor };
            var bar = new Forms.TableLayoutPanel { Name = "fullScreenToolbar", Anchor = Forms.AnchorStyles.Top | Forms.AnchorStyles.Left | Forms.AnchorStyles.Right,
                Size = new(fullScreenHost.ClientSize.Width, 1), AutoSize = true, Visible = false, ColumnCount = 5, RowCount = 1, Padding = new Forms.Padding(16, 4, 8, 4), BackColor = Canvas };
            bar.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
            bar.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.AutoSize));
            bar.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.AutoSize));
            bar.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.AutoSize));
            bar.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.AutoSize));
            bar.Controls.Add(fullScreenStatus, 0, 0); bar.Controls.Add(fullScreenCharts, 1, 0); bar.Controls.Add(fullScreenChat, 2, 0);
            bar.Controls.Add(exitFullScreen, 3, 0); bar.Controls.Add(fullScreenEndSupport, 4, 0);
            AppTheme.Apply(fullScreenChat);
            // Create the destination before reparenting the live native viewer.
            Controls.Add(fullScreenHost);
            fullScreenHost.CreateControl();
            fullScreenHost.Controls.Add(screenSurface); fullScreenHost.Controls.Add(bar);
            fullScreenToolbar = bar; bar.BringToFront(); fullScreenToolbarVisibility = new(); fullScreenToolbarVisibility.Reveal(Environment.TickCount64);
            shell.Visible = false; fullScreenHost.BringToFront();
            WindowState = Forms.FormWindowState.Normal; FormBorderStyle = Forms.FormBorderStyle.None; Bounds = display;
        }
        else
        {
            fullScreenToolbarTimer.Stop();
            var previous = fullScreenHost!; fullScreenHost = null; fullScreenToolbar = null;
            viewerHost!.Controls.Add(screenSurface, 0, 0);
            fullScreenChat.Parent!.Controls.Remove(fullScreenChat);
            exitFullScreen.Parent!.Controls.Remove(exitFullScreen);
            fullScreenEndSupport.Parent!.Controls.Remove(fullScreenEndSupport);
            fullScreenStatus.Parent!.Controls.Remove(fullScreenStatus);
            fullScreenCharts.Parent!.Controls.Remove(fullScreenCharts);
            Controls.Remove(previous); previous.Dispose(); shell.Visible = true;
            FormBorderStyle = Forms.FormBorderStyle.Sizable; Bounds = windowedBounds; WindowState = windowedState;
        }
        ResumeLayout(true);
        if (fullScreenHost is { } host)
        {
            host.Bounds = ClientRectangle;
            fullScreenToolbar!.Width = host.ClientSize.Width;
            fullScreenToolbar.Height = fullScreenToolbar.GetPreferredSize(new Size(host.ClientSize.Width, 0)).Height;
            RefreshFullScreenToolbar(); RefreshViewerTimers(); host.Show();
        }
        Refresh();
        if (chatOpen) chatPanel.FocusComposer();
        else screen.Focus();
    }

    private bool CanRefreshResourcesAutomatically() => supportSession && heartbeatHealthy && client?.Connection.IsAndroid != true && rolePages.SelectedIndex == 1 &&
        !clientUpdateBusy && !powerBusy && !terminating && !trayVisible && WindowState != Forms.FormWindowState.Minimized &&
        IsDirectResourceRoute(client?.ActiveRoute);

    internal static bool IsDirectResourceRoute(string? route) => route is "Direct LAN" or "Direct WAN";

    private void UpdateResourceCharts(System.Text.Json.JsonElement sample)
    {
        remoteDeviceName = sample.Str("machine", remoteDeviceName);
        double? cpu = NullableDouble(sample, "cpuPercentTotalMachine"), total = NullableDouble(sample, "physicalMemoryTotalBytes"), available = NullableDouble(sample, "physicalMemoryAvailableBytes");
        double? memory = total is > 0 && available is >= 0 ? Math.Clamp((total.Value - available.Value) / total.Value * 100, 0, 100) : null;
        double? disk = NullableDouble(sample, "diskBusyPercent"), gpu = NullableDouble(sample, "gpuPercent");
        headerCharts.Add(cpu, memory, disk, gpu); fullScreenCharts.Add(cpu, memory, disk, gpu);
    }
}
