using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private readonly Forms.Label computerCount = ConnectionLabel("computerCount", 20.5f, true);
    private readonly Forms.Label computerTotal = ConnectionLabel("computerTotal", 20.5f, true);
    private readonly Forms.Button addPhone = Button(() => UiText.Get("PhoneAdd"), "addPhone");
    private readonly Forms.Label computerSummary = ConnectionLabel("computerSummary", 12.5f);
    private readonly Forms.Label updateExplanation = ConnectionLabel("updateExplanation", 12.5f);
    private readonly Forms.Label updateElapsed = ConnectionLabel("updateElapsed", 22.5f, true);
    private readonly Forms.Label updateRemaining = ConnectionLabel("updateRemaining", 22.5f, true);
    private readonly Forms.Label remainingCaption = ConnectionLabel("updateRemainingCaption", 11.5f);
    private readonly Forms.Label connectionReadyNote = ConnectionLabel("connectionReadyNote", 10.5f);
    private readonly Forms.Control connectionIdentityDot = new() { Size = new(14, 14), Visible = false };
    private readonly UpdateTimeline updateTimeline = new() { Dock = Forms.DockStyle.Top, Height = 52 * UpdateTimeline.StepCount, BackColor = Canvas };
    private readonly WorkspaceButton connectionSettingsToggle = ConnectionDisclosure("connectionSettingsToggle", "ConnectionSettings");
    private readonly Forms.TableLayoutPanel connectionSettings = ConnectionStack("connectionSettings");
    private readonly Forms.Label connectionSettingsNote = ConnectionLabel("connectionSettingsNote", 10.5f);
    private readonly UiGlyph.GlyphView selectedIcon = UiGlyph.Icon(UiGlyph.Computer, 76, PrimaryText);
    private readonly WorkspaceButton deviceActions = new()
    {
        Name = "deviceActions", Glyph = UiGlyph.More, Size = new(46, 36), Margin = new(0, 7, 0, 0),
        FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderColor = Divider }, BackColor = Surface, ForeColor = PrimaryText
    };
    private Forms.Panel? peerViewport;
    private Forms.Panel? computerHeader;
    private (Size Viewport, int NaturalHeight, int Dpi, string Language) computerListLayout;
    private Forms.Control? connectionPairRow;
    private Forms.Control? connectionActionRule;
    private readonly Forms.Timer peerActivityTimer = new() { Interval = 50 };
    private Size roundedProgressSize;
    private bool showingFleetUpdate;
    private FleetDevice? SelectedFleetUpdate => FleetBusy && selectedPeer != null &&
        fleet.TryGetValue(DeviceKey(selectedPeer), out var device) && NeedsFleetProgressAnimation(device.State) ? device : null;

    private static Forms.Label ConnectionLabel(string name, float size = 11.5f, bool bold = false) => new WorkspaceLabel
    {
        Name = name, AutoSize = true, Dock = Forms.DockStyle.Top, Margin = Forms.Padding.Empty,
        Font = new Font("Segoe UI", size, bold ? FontStyle.Bold : FontStyle.Regular), ForeColor = bold ? PrimaryText : SecondaryText
    };
    private static Forms.TableLayoutPanel ConnectionStack(string name) => new ConnectionLayoutPanel
    {
        Name = name, Dock = Forms.DockStyle.Top, AutoSize = true, AutoSizeMode = Forms.AutoSizeMode.GrowAndShrink,
        ColumnCount = 1, RowCount = 0, ColumnStyles = { new(Forms.SizeType.Percent, 100) }, Size = Size.Empty, Margin = Forms.Padding.Empty
    };
    private static void ConnectionRow(Forms.TableLayoutPanel stack, Forms.Control control, int gap = 0)
    {
        int row = stack.RowCount++;
        stack.RowStyles.Add(new(Forms.SizeType.AutoSize));
        control.Margin = new(0, gap, 0, 0); stack.Controls.Add(control, 0, row);
    }
    private static Forms.Control ConnectionRule() => new Forms.Panel { Dock = Forms.DockStyle.Top, Height = 1, BackColor = Divider, Margin = new(0, 16, 0, 12) };

    private static WorkspaceButton ConnectionDisclosure(string name, string key) => new WorkspaceButton
    {
        Name = name, Glyph = UiGlyph.Right, Dock = Forms.DockStyle.Top, Height = 49, DisclosureStyle = true,
        Font = new Font("Segoe UI", 12.5f), FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderSize = 0 },
        BackColor = Canvas, ForeColor = PrimaryText, TextAlign = ContentAlignment.MiddleLeft, Padding = new(8, 0, 0, 0)
    }.WithText(() => UiText.Get(key));

    private static void ToggleDisclosure(WorkspaceButton button, Forms.Control content)
    {
        content.Visible = !content.Visible;
        button.Glyph = content.Visible ? UiGlyph.Down : UiGlyph.Right;
        button.Invalidate();
    }

    internal static string DeviceDisplayName(Peer peer)
    {
        const string suffix = " (Android)";
        return peer.IsAndroid && peer.Name.EndsWith(suffix, StringComparison.Ordinal) && peer.Name.Length > suffix.Length
            ? peer.Name[..^suffix.Length] : peer.Name;
    }

    private PagePanel BuildConnectionPage()
    {
        var page = new PagePanel(() => UiText.Connection) { BackColor = Canvas, Padding = new(22, 18, 22, 20) };
        var columns = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Fill, ColumnCount = 3, RowCount = 1, Margin = Forms.Padding.Empty };
        columns.ColumnStyles.Add(new(Forms.SizeType.Percent, PrivateInternet ? 62.2f : 50));
        columns.ColumnStyles.Add(new(Forms.SizeType.Absolute, 1));
        columns.ColumnStyles.Add(new(Forms.SizeType.Percent, PrivateInternet ? 37.8f : 50));
        columns.RowStyles.Add(new(Forms.SizeType.Percent, 100));
        columns.Controls.Add(BuildPeerList(), 0, 0);
        columns.Controls.Add(new Forms.Panel { Dock = Forms.DockStyle.Fill, BackColor = Divider, Margin = Forms.Padding.Empty }, 1, 0);
        columns.Controls.Add(BuildConnectionForm(), 2, 0); page.Controls.Add(columns); return page;
    }

    private Forms.Control BuildPeerList()
    {
        var panel = new Forms.Panel { Dock = Forms.DockStyle.Fill, Padding = new(0, 7, 23, 0), Margin = Forms.Padding.Empty };
        var toolbar = new Forms.Panel { Name = "connectionToolbar", Dock = Forms.DockStyle.Top, Height = 57 };
        computerCount.Anchor = Forms.AnchorStyles.Top | Forms.AnchorStyles.Left; computerCount.Dock = Forms.DockStyle.None;
        computerTotal.Dock = Forms.DockStyle.None; computerTotal.ForeColor = Color.FromArgb(131, 151, 175);
        ((WorkspaceButton)discoverButton).Glyph = UiGlyph.Refresh;
        ((WorkspaceButton)addPhone).Glyph = UiGlyph.AddPhone;
        addPhone.MinimumSize = new(124, 42);
        addPhone.Click += (_, _) => AddPhone();
        ((WorkspaceButton)updateAllDevices).Glyph = UiGlyph.Update;
        updateAllDevices.BackColor = Surface; updateAllDevices.ForeColor = PrimaryText; updateAllDevices.FlatAppearance.BorderSize = 1;
        updateAllDevices.MinimumSize = new(130, 42); discoverButton.MinimumSize = new(114, 42);
        foreach (var button in new[] { discoverButton, updateAllDevices, addPhone }) { button.Font = new Font("Segoe UI", 11.5f); button.Padding = new(5, 0, 5, 0); }
        var toolbarActions = PrivateInternet ? ControlRow(discoverButton, updateAllDevices) : ControlRow(discoverButton);
        foreach (Forms.Control button in toolbarActions.Controls) button.Margin = new(0, 0, button.Margin.Right, 0);
        toolbarActions.Dock = Forms.DockStyle.None;
        toolbar.Controls.AddRange([computerCount, computerTotal, toolbarActions]);
        if (PrivateInternet) toolbar.Controls.Add(addPhone);
        void LayoutToolbar()
        {
            var actions = toolbarActions.GetPreferredSize(Size.Empty);
            int captionWidth = computerCount.PreferredSize.Width + computerTotal.PreferredSize.Width + HeaderPixels(12);
            int phoneWidth = PrivateInternet ? addPhone.PreferredSize.Width + HeaderPixels(12) : 0;
            bool narrow = toolbar.Width < captionWidth + phoneWidth + actions.Width + HeaderPixels(24);
            int rowHeight = Math.Max(HeaderPixels(44), actions.Height);
            computerCount.Location = new(0, narrow ? 0 : (rowHeight - computerCount.Height) / 2);
            computerTotal.Location = new(computerCount.Right + HeaderPixels(12), computerCount.Top);
            toolbarActions.SetBounds(narrow ? 0 : Math.Max(0, toolbar.Width - actions.Width), narrow ? Math.Max(computerCount.Height, rowHeight) + HeaderPixels(8) : 0, actions.Width, actions.Height);
            if (PrivateInternet) addPhone.Location = new(Math.Max(0, (narrow ? toolbar.Width : toolbarActions.Left - HeaderPixels(12)) - addPhone.PreferredSize.Width), 0);
            toolbar.Height = toolbarActions.Top + rowHeight + HeaderPixels(13);
        }
        toolbar.SizeChanged += (_, _) => LayoutToolbar();
        computerCount.TextChanged += (_, _) => LayoutToolbar();
        computerTotal.TextChanged += (_, _) => LayoutToolbar();
        toolbarActions.SizeChanged += (_, _) => LayoutToolbar();
        addPhone.SizeChanged += (_, _) => LayoutToolbar();
        peerViewport = new Forms.Panel { Dock = Forms.DockStyle.Fill, Margin = Forms.Padding.Empty };
        peers.Dock = Forms.DockStyle.None; peers.LogicalRowHeight = 48; peers.HeaderStyle = Forms.ColumnHeaderStyle.None;
        peers.ShowItemToolTips = true;
        peerActivityTimer.Tick += (_, _) =>
        {
            if (movingOrSizing) return;
            if (peers.Visible && WindowState != Forms.FormWindowState.Minimized) peers.Invalidate();
            else peerActivityTimer.Stop();
        };
        peers.Columns.Add(UiText.Name, 220).WithText(() => UiText.Name);
        peers.Columns.Add(PrivateInternet ? UiText.DeviceVersion : UiText.Address, 160).WithText(() => PrivateInternet ? UiText.DeviceVersion : UiText.Address);
        peers.Columns.Add(UiText.State, 200).WithText(() => UiText.State);
        if (PrivateInternet) { peers.Columns.Add(UiText.DeviceProgress, 0); peers.Columns[2].DisplayIndex = 1; }
        computerHeader = new Forms.Panel { Name = "computerTableHeader", Height = 38, BackColor = Color.FromArgb(235, 242, 246) };
        computerHeader.Paint += (_, e) => DrawComputerTableHeader(e.Graphics);
        peerViewport.Controls.Add(computerSummary); peerViewport.Controls.Add(peers); peerViewport.Controls.Add(computerHeader);
        computerSummary.Dock = Forms.DockStyle.None;
        peerViewport.SizeChanged += (_, _) => LayoutComputerList();
        discoveryState.Dock = Forms.DockStyle.Bottom; discoveryState.Padding = new(0, 8, 0, 0);
        discoveryState.TextChanged += (_, _) => discoveryState.Visible = discoveryState.Text.Length > 0;
        panel.Controls.AddRange([peerViewport, discoveryState, toolbar]);
        InitializeFleet(); return panel;
    }

    private void AddPhone()
    {
        if (!PrivateInternet || !isUpdateAdmin || supportSession || pairingBusy || terminating) return;
        try
        {
            new UpdateAdminStore(root).RequireController();
            var relay = InternetSettings.Load(root) ?? throw new InvalidOperationException();
            using var dialog = new PhoneEnrollmentDialog(this, relay, root);
            if (dialog.ShowDialog(this) == Forms.DialogResult.OK && dialog.ApprovedName is { } name)
                discoveryState.SetText(() => UiText.Format(UiText.Get("PhoneApproved"), name));
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or InvalidOperationException or
            System.Security.Cryptography.CryptographicException or System.Text.Json.JsonException or ArgumentException)
        {
            discoveryState.SetText(() => UiText.InternetSetupRequired);
        }
    }

    private void LayoutComputerList()
    {
        if (peerViewport == null || peers.Columns.Count < 3) return;
        int headerHeight = HeaderPixels(38);
        int rowHeight = peers.Items.Count > 0 && peers.IsHandleCreated ? peers.GetItemRect(0).Height : HeaderPixels(49);
        int naturalHeight = peers.Items.Count * rowHeight + 1;
        var layout = (peerViewport.ClientSize, naturalHeight, DeviceDpi, System.Globalization.CultureInfo.CurrentUICulture.Name);
        if (computerListLayout == layout) return;
        computerListLayout = layout;
        int availableHeight = Math.Max(HeaderPixels(36), peerViewport.Height - HeaderPixels(82));
        int width = Math.Max(0, peerViewport.ClientSize.Width - (naturalHeight > availableHeight ? Forms.SystemInformation.VerticalScrollBarWidth : 0));
        bool compact = PrivateInternet && width < HeaderPixels(640);
        int name = width * (compact ? 57 : PrivateInternet ? 45 : 40) / 100;
        int version = compact ? 0 : width * (PrivateInternet ? 225 : 310) / 1000;
        peers.Columns[0].Width = name;
        peers.Columns[1].Width = version;
        peers.Columns[2].Width = width - name - version;
        if (PrivateInternet) peers.Columns[3].Width = 0;
        peers.SetBounds(0, headerHeight, peerViewport.ClientSize.Width, Math.Min(availableHeight, naturalHeight));
        computerHeader?.SetBounds(0, 0, peerViewport.Width, headerHeight); computerHeader?.Invalidate();
        computerSummary.SetBounds(0, peers.Bottom + HeaderPixels(12), peerViewport.Width, HeaderPixels(28));
    }

    private Forms.Control BuildConnectionForm()
    {
        var viewport = new Forms.Panel { Name = "connectionInspector", Dock = Forms.DockStyle.Fill, AutoScroll = true, Padding = new(30, 0, 0, 0), Margin = Forms.Padding.Empty };
        var stack = ConnectionStack("connectionContent");
        var identity = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Top, Height = 105, Padding = new(0, 4, 0, 0), ColumnCount = 3, RowCount = 1, Margin = Forms.Padding.Empty };
        identity.RowStyles.Add(new(Forms.SizeType.Percent, 100));
        identity.ColumnStyles.Add(new(Forms.SizeType.Absolute, 98)); identity.ColumnStyles.Add(new(Forms.SizeType.Percent, 100));
        identity.ColumnStyles.Add(new(Forms.SizeType.AutoSize));
        var identityText = ConnectionStack("selectedComputerIdentity");
        ConnectionRow(identityText, ConnectionLabel("selectedComputerCaption", 10.5f).WithText(() => UiText.Get("ConnectionSelectedComputer")));
        selectedPeerName.Name = "selectedPeerName"; selectedPeerName.Dock = Forms.DockStyle.Top; selectedPeerName.Font = new Font("Segoe UI", 20, FontStyle.Bold);
        selectedPeerAddress.Dock = Forms.DockStyle.Top; selectedPeerAddress.Font = new Font("Segoe UI", 12);
        if (PrivateInternet) { selectedPeerName.SetText(() => UiText.SelectComputer); selectedPeerAddress.SetText(""); }
        ConnectionRow(identityText, selectedPeerName);
        var identityStatus = ControlRow(connectionIdentityDot, selectedPeerAddress);
        connectionIdentityDot.Margin = new(0, 4, 10, 4);
        connectionIdentityDot.Paint += (_, e) => DrawDeviceDot(e.Graphics, connectionIdentityDot.ClientRectangle, connectionIdentityDot.ForeColor);
        ConnectionRow(identityText, identityStatus);
        selectedIcon.Margin = new(0, 2, 0, 0);
        identity.Controls.Add(selectedIcon, 0, 0); identity.Controls.Add(identityText, 1, 0);
        var actions = new Forms.ContextMenuStrip { ShowImageMargin = false };
        AppTheme.ConfigureMenu(actions);
        var maintenance = actions.Items.Add("", null, (_, _) => ShowSelectedMaintenance());
        maintenance.Name = "maintainComputer";
        var remove = actions.Items.Add("", null, async (_, _) => await RemoveSelectedComputerAsync());
        remove.Name = "removeComputer";
        deviceActions.Click += (_, _) =>
        {
            maintenance.Text = UiText.Get("MaintTitle") + "…";
            maintenance.Visible = CanMaintainComputer;
            remove.Enabled = CanRemoveComputer;
            remove.Text = UiText.Get("ConnectionRemoveComputer");
            remove.ForeColor = AppTheme.Ink(DestructiveText);
            actions.Show(deviceActions, new Point(deviceActions.Width, deviceActions.Height), Forms.ToolStripDropDownDirection.BelowLeft);
        };
        deviceActions.Disposed += (_, _) => actions.Dispose();
        identity.Controls.Add(deviceActions, 2, 0);
        ConnectionRow(stack, identity);
        connectionActionRule = ConnectionRule();
        ConnectionRow(stack, connectionActionRule);
        BuildConnectionProgress(); ConnectionRow(stack, updateProgressArea, 20);
        connectionState.Dock = Forms.DockStyle.Top; connectionState.MaximumSize = Size.Empty; connectionState.Font = new Font("Segoe UI", 12.5f); connectionState.ForeColor = PrimaryText;
        ConnectionRow(stack, connectionState, 14);
        if (!PrivateInternet)
        {
            ConnectionRow(stack, ConnectionLabel("connectionAddressLabel").WithText(() => UiText.IpOrManual), 12);
            host.Dock = Forms.DockStyle.Top; ConnectionRow(stack, host, 5);
            ConnectionRow(stack, ConnectionLabel("connectionCodeLabel").WithText(() => UiText.SixDigitCode), 12);
            code.Width = 150; code.Font = new Font("Consolas", 20); code.MaxLength = 6; code.TextAlign = Forms.HorizontalAlignment.Center;
            ConnectionRow(stack, ControlRow(code, pairButton), 5);
        }
        else
        {
            pairButton.MinimumSize = new(206, 41);
            pairButton.Font = new Font("Segoe UI", 12);
            connectionPairRow = ControlRow(pairButton);
            ConnectionRow(stack, connectionPairRow, 12);
        }
        ConnectionRow(stack, BuildConnectionDetails(), 24);
        ConnectionRow(stack, ConnectionRule());
        connectionSettingsToggle.Click += (_, _) => ToggleDisclosure(connectionSettingsToggle, connectionSettings);
        ConnectionRow(stack, connectionSettingsToggle);
        connectionSettings.Padding = new(32, 0, 0, 0);
        ConnectionRow(connectionSettings, BuildCursorNicknameFields());
        if (PrivateInternet) ConnectionRow(connectionSettings, BuildWanAddressFields(), 16);
        ConnectionRow(connectionSettings, wakeSection, 8);
        ((WorkspaceButton)wakePc).Glyph = UiGlyph.Wake; ((WorkspaceButton)configureWake).Glyph = UiGlyph.Settings;
        wakePc.MinimumSize = new(192, 38); configureWake.MinimumSize = new(192, 38);
        wakePc.Font = configureWake.Font = new Font("Segoe UI", 11);
        configureWake.WithText(() => UiText.WakeSettings + "…");
        wakePc.WithText(() => UiText.Get("ConnectionWakeComputer"));
        updateClientButton.Visible = false;
        ConnectionRow(connectionSettings, BuildWakeControls(), 4);
        connectionSettingsNote.WithText(() => UiText.Get("ConnectionSettingsBusy"));
        ConnectionRow(connectionSettings, connectionSettingsNote, 2);
        ConnectionRow(stack, connectionSettings);
        connectionSettings.Visible = false;
        ConnectionRow(stack, ConnectionRule());
        viewport.Controls.Add(stack);
        void LayoutContent()
        {
            int width = Math.Max(180, viewport.ClientSize.Width - viewport.Padding.Horizontal);
            stack.Width = width;
            bool compact = width < HeaderPixels(365);
            int iconColumn = HeaderPixels(compact ? 53 : 98);
            identity.ColumnStyles[0].Width = iconColumn;
            int iconSize = HeaderPixels(compact ? 44 : 76);
            selectedIcon.Size = new(iconSize, iconSize);
            int textWidth = Math.Max(80, width - iconColumn - deviceActions.Width);
            selectedPeerName.MaximumSize = new(textWidth, 0);
            selectedPeerAddress.MaximumSize = new(Math.Max(80, textWidth - HeaderPixels(24)), 0);
            identity.Height = Math.Max(HeaderPixels(105), identityText.GetPreferredSize(new(textWidth, 0)).Height + HeaderPixels(12));
            foreach (var label in new[] { connectionState, updateExplanation, connectionSettingsNote }) label.MaximumSize = new(width, 0);
            viewport.AutoScrollMinSize = new(0, stack.Height);
        }
        selectedPeerName.TextChanged += (_, _) => LayoutContent();
        stack.SizeChanged += (_, _) => LayoutContent(); viewport.SizeChanged += (_, _) => LayoutContent();
        return viewport;
    }

    private void ShowSelectedMaintenance()
    {
        if (!CanMaintainComputer || selectedPeer is not { } target) return;
#if RD_NATIVE_DESKTOP
        using var dialog = new MaintenanceForm(Handle, root, DeviceDisplayName(target), target.Fingerprint);
        dialog.ShowModal();
#else
        using var dialog = new MaintenanceForm(this, root, DeviceDisplayName(target), target.Fingerprint);
        dialog.ShowModal(this);
#endif
    }

    private bool CanMaintainComputer => PrivateInternet && isUpdateAdmin && selectedPeer is { IsAndroid: false } peer &&
        MaintenanceOrder.Hash(peer.Fingerprint) && !RosterBusy && !pairingBusy && !clientUpdateBusy && !FleetBusy && !terminating && !quitting;

    private bool CanRemoveComputer => !RosterBusy && isUpdateAdmin && !supportSession && !pairingBusy && !clientUpdateBusy &&
        !FleetBusy && !fleetRefreshing && !wakeBusy && !terminating && !quitting;

    private async Task RemoveSelectedComputerAsync()
    {
        if (selectedPeer is not { } peer || !CanRemoveComputer) return;
        string key = DeviceKey(peer);
        removingComputer = true;
        try
        {
            string confirm = managedRoster ? "ConnectionRemoveEverywhere" : "ConnectionRemoveConfirm";
            if (Forms.MessageBox.Show(this, UiText.Format(UiText.Get(confirm), peer.Name),
                UiText.Get("ConnectionRemoveTitle"), Forms.MessageBoxButtons.YesNo, Forms.MessageBoxIcon.Warning,
                Forms.MessageBoxDefaultButton.Button2) != Forms.DialogResult.Yes || quitting || !isUpdateAdmin || !fleet.ContainsKey(key)) return;
            if (managedRoster)
            {
                var members = await ExchangeRosterAsync(CancellationToken.None, key);
                if (quitting || IsDisposed) return;
                if (members == null)
                {
                    connectionState.SetText(() => UiText.Get("ConnectionRemoveUnconfirmed"));
                    return;
                }
                ApplyRoster(members);
            }
            else
            {
                computerStore.Remove(peer, fleet.Values);
                fleet.Remove(key);
                fleetProgress.Remove(key);
                discoveredPeers.RemoveAll(candidate => computerStore.IsRemoved(DeviceKey(candidate)));
                if (client?.Connection is { } saved && StringComparer.OrdinalIgnoreCase.Equals(saved.Fingerprint, key)) client = null;
                ClearComputerSelection();
                RenderPeers();
            }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.Security.Cryptography.CryptographicException)
        {
            connectionState.SetText(UiText.FailurePrefix + ex.Message);
        }
        finally
        {
            removingComputer = false;
            if (!IsDisposed) { RefreshControllerControls(); ScheduleDirectUpdates(); }
        }
    }

    private void ClearComputerSelection()
    {
        selectedPeer = null; selectedFingerprint = ""; host.SetText(""); code.SetText("");
        selectedPeerName.SetText(() => UiText.SelectComputer); selectedPeerAddress.SetText("");
        connectionState.SetText(() => UiText.PrivateConnectInstructions);
    }

    private void BuildConnectionProgress()
    {
        updateProgressArea.AutoSize = true; updateProgressArea.AutoSizeMode = Forms.AutoSizeMode.GrowAndShrink; updateProgressArea.RowCount = 0;
        updateProgressArea.ColumnStyles.Add(new(Forms.SizeType.Percent, 100));
        updateProgressText.AutoSize = true; updateProgressText.Font = new Font("Segoe UI", 21.5f, FontStyle.Bold); updateProgressText.ForeColor = PrimaryText;
        ConnectionRow(updateProgressArea, updateProgressText);
        ConnectionRow(updateProgressArea, updateExplanation);
        updateProgressTrack.Height = 12; updateProgressTrack.Dock = Forms.DockStyle.Top; updateProgressTrack.Controls.Add(updateProgressFill);
        updateProgressTrack.SizeChanged += (_, _) => { ControlRegions.ApplyRounded(updateProgressTrack, ref roundedProgressSize, HeaderPixels(6)); RefreshUpdateProgress(); };
        ConnectionRow(updateProgressArea, updateProgressTrack, 16);
        var metrics = new ConnectionLayoutPanel { Dock = Forms.DockStyle.Top, AutoSize = true, AutoSizeMode = Forms.AutoSizeMode.GrowAndShrink, ColumnCount = 2, RowCount = 2, Margin = Forms.Padding.Empty };
        metrics.RowStyles.Add(new(Forms.SizeType.AutoSize)); metrics.RowStyles.Add(new(Forms.SizeType.AutoSize));
        metrics.ColumnStyles.Add(new(Forms.SizeType.Percent, 45)); metrics.ColumnStyles.Add(new(Forms.SizeType.Percent, 55));
        metrics.Controls.Add(ConnectionLabel("updateElapsedCaption", 11.5f).WithText(() => UiText.Get("ConnectionElapsed")), 0, 0);
        metrics.Controls.Add(remainingCaption, 1, 0); metrics.Controls.Add(updateElapsed, 0, 1); metrics.Controls.Add(updateRemaining, 1, 1);
        ConnectionRow(updateProgressArea, metrics, 16); ConnectionRow(updateProgressArea, updateTimeline, 8);
        ConnectionRow(updateProgressArea, connectionReadyNote.WithText(() => UiText.Get("ConnectionOpensWhenReady")), 4);
    }

    private bool PeerIsSynchronizing(Peer peer) => FleetBusy && fleet.TryGetValue(DeviceKey(peer), out var device) && NeedsFleetProgressAnimation(device.State) ||
        (synchronizingAgent || clientUpdateBusy) && (client != null && Safety.Equal(peer.Fingerprint, client.Connection.Fingerprint) || selectedPeer?.Fingerprint == peer.Fingerprint);

    private void RefreshConnectionPresentation()
    {
        addPhone.Enabled = isUpdateAdmin && !supportSession && !pairingBusy && !terminating;
        RefreshCursorNickname();
        bool fleetUpdating = SelectedFleetUpdate != null;
        if (fleetUpdating)
        {
            updateProgressArea.Visible = true;
            AppTheme.SetColors(updateProgressFill, background: Teal);
            AppTheme.SetColors(updateProgressText, foreground: PrimaryText);
            RefreshUpdateProgress();
        }
        else if (showingFleetUpdate) updateProgressArea.Visible = false;
        showingFleetUpdate = fleetUpdating;
        connectionReadyNote.Visible = !fleetUpdating;
        computerCount.SetText(UiText.Get("ConnectionComputers")); computerTotal.SetText(fleet.Count.ToString());
        int syncing = fleet.Values.Count(d => PeerIsSynchronizing(d.Peer));
        peerActivityTimer.Enabled = syncing > 0 && peers.Visible && WindowState != Forms.FormWindowState.Minimized;
        int online = fleet.Values.Count(d => d.Online && !PeerIsSynchronizing(d.Peer));
        int offline = fleet.Count - online - syncing;
        var summary = new List<string>();
        if (syncing > 0) summary.Add(UiText.Format(UiText.Get(!FleetBusy && (connectedUpdateReport?.Stage is "restarting" or "finalizing") ? "ConnectionReconnectingCount" : "ConnectionSyncCount"), syncing));
        if (online > 0) summary.Add(UiText.Format(UiText.Get("ConnectionOnlineCount"), online));
        if (offline > 0 || fleet.Count == 0) summary.Add(UiText.Format(UiText.Get("ConnectionOfflineCount"), offline));
        computerSummary.SetText(string.Join(" · ", summary));
        var selected = selectedPeer == null ? null : fleet.GetValueOrDefault(DeviceKey(selectedPeer));
        if ((synchronizingAgent || supportSession || pairingBusy) && client != null)
        {
            selected = fleet.GetValueOrDefault(client.Connection.Fingerprint) ?? selected;
            selectedPeerName.SetText((selected?.Peer ?? selectedPeer) is { } target ? DeviceDisplayName(target) : client.Connection.Host);
        }
        bool updating = synchronizingAgent || clientUpdateBusy || fleetUpdating;
        bool connected = supportSession && heartbeatHealthy && !updating && !terminating;
        bool hideConnectAction = PrivateInternet && connected;
        bool retry = PrivateInternet && selected is { Online: false } && !pairingBusy && !supportSession;
        selectedIcon.Glyph = (supportSession ? client?.Connection.IsAndroid : selectedPeer?.IsAndroid) == true ? UiGlyph.Phone : UiGlyph.Computer;
        connectionIdentityDot.Visible = PrivateInternet && (selected != null || connected) && !updating;
        AppTheme.SetColors(connectionIdentityDot, foreground: connected || selected?.Online == true ? Teal : SecondaryText);
        if (updating) selectedPeerAddress.SetText(() => UiText.Get("ConnectionAgentUpdate"));
        else if (supportSession && PrivateInternet) selectedPeerAddress.SetText(() => heartbeatHealthy ? UiText.Connected : UiText.Reconnecting);
        else if (!pairingBusy && !supportSession && selected != null)
            selectedPeerAddress.SetText(!selected.Online ? UiText.Get("ConnectionOffline") : selected.State == "busy" ? UiText.DeviceInUse : UiText.Get("ConnectionOnline"));
        foreach (Forms.ListViewItem item in peers.Items)
        {
            if (item.Tag is not Peer peer || !fleet.TryGetValue(DeviceKey(peer), out var device)) continue;
            string state = PeerIsSynchronizing(peer) ? ConnectionStageTitle(FleetBusy ? device.State : connectedUpdateReport?.Stage ?? "preparing")
                : IsActiveDevice(peer) ? heartbeatHealthy ? UiText.Connected : UiText.Reconnecting
                : !device.Online ? UiText.Get("ConnectionOffline")
                : device.State is "phone" or "current" or "available" ? UiText.Get("ConnectionOnline") : FleetState(device);
            if (item.SubItems[2].Text != state) item.SubItems[2].Text = state;
            string tip = $"{peer.Name} · {FleetState(device)}" + (device.Version.Length > 0 ? $" · {device.Version}" : "");
            if (item.ToolTipText != tip) item.ToolTipText = tip;
        }
        connectionState.Visible = !updating && !hideConnectAction;
        pairButton.Visible = !PrivateInternet || !updating && !hideConnectAction;
        ((WorkspaceButton)pairButton).Glyph = retry ? UiGlyph.Refresh : "";
        pairButton.SetText(pairingBusy ? UiText.Connecting : supportSession ? UiText.Connected : retry ? UiText.Get("ConnectionRetry") :
            PrivateInternet && selected is { Online: true, SignInReady: true } ? UiText.Get("ConnectionConnectSignIn") : UiText.Connect);
        deviceActions.AccessibleName = UiText.Get("ConnectionDeviceActions");
        deviceActions.Visible = selectedPeer != null && selected != null;
        deviceActions.Enabled = deviceActions.Visible && (CanRemoveComputer || CanMaintainComputer);
        if (connectionActionRule != null) connectionActionRule.Visible = !hideConnectAction;
        if (connectionPairRow != null) connectionPairRow.Visible = !updating && !hideConnectAction;
        connectionSettingsNote.Visible = pairingBusy || clientUpdateBusy || FleetBusy;
        bool interrupted = updateProgressFill.BackColor == DestructiveText;
        if (updateTimeline.Interrupted != interrupted)
        {
            updateTimeline.Interrupted = interrupted;
            updateTimeline.Invalidate();
        }
        RefreshConnectionDetails();
        LayoutComputerList();
    }

    private void DrawComputerHeader(object? sender, Forms.DrawListViewColumnHeaderEventArgs e)
    {
        using var back = new SolidBrush(AppTheme.Background(Color.FromArgb(237, 242, 245))); e.Graphics.FillRectangle(back, e.Bounds);
        using var font = new Font("Segoe UI", 9);
        Forms.TextRenderer.DrawText(e.Graphics, e.Header?.Text.ToUpperInvariant(), font, Rectangle.Inflate(e.Bounds, -12, 0), AppTheme.Ink(SecondaryText),
            Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.EndEllipsis | Forms.TextFormatFlags.NoPrefix);
    }

    private void DrawComputerTableHeader(Graphics graphics)
    {
        if (peers.Columns.Count < 3 || computerHeader == null) return;
        using var font = new Font("Segoe UI", 11);
        int left = 0;
        foreach (int index in PrivateInternet ? new[] { 0, 2, 1 } : new[] { 0, 1, 2 })
        {
            int width = peers.Columns[index].Width;
            if (width <= 0) continue;
            int inset = HeaderPixels(peers.Width < HeaderPixels(640) ? 14 : index == 0 ? 34 : 24);
            string caption = index == 0 ? UiText.Get("ConnectionComputer") : peers.Columns[index].Text;
            Forms.TextRenderer.DrawText(graphics, caption.ToUpperInvariant(), font, new Rectangle(left + inset, 0, Math.Max(0, width - inset), computerHeader.Height), AppTheme.Ink(SecondaryText),
                Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.EndEllipsis);
            using var pen = new Pen(AppTheme.Line(Divider)); graphics.DrawLine(pen, left, 0, left, computerHeader.Height);
            left += width;
        }
    }

    private static void DrawDeviceDot(Graphics graphics, Rectangle bounds, Color color)
    {
        using var dot = new SolidBrush(AppTheme.Ink(color));
        graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
        graphics.FillEllipse(dot, bounds.X, bounds.Y, bounds.Width - 1, bounds.Height - 1);
    }

    private void DrawComputerCell(object? sender, Forms.DrawListViewSubItemEventArgs e)
    {
        if (e.Item?.Tag is not Peer peer || e.ColumnIndex == 3 || e.Bounds.Width <= 0) return;
        bool syncing = PeerIsSynchronizing(peer);
        Color background = e.Item.Selected || syncing ? Color.FromArgb(227, 246, 248) : Surface;
        using var back = new SolidBrush(AppTheme.Background(background)); e.Graphics.FillRectangle(back, e.Bounds);
        using var border = new Pen(AppTheme.Line(Divider)); e.Graphics.DrawLine(border, e.Bounds.Left, e.Bounds.Bottom - 1, e.Bounds.Right, e.Bounds.Bottom - 1);
        bool compact = peers.Width < HeaderPixels(640);
        var bounds = Rectangle.Inflate(e.Bounds, -HeaderPixels(compact ? 14 : e.ColumnIndex == 0 ? 33 : 22), 0);
        string text = e.SubItem?.Text ?? "", detail = "";
        fleet.TryGetValue(DeviceKey(peer), out var device);
        if (e.ColumnIndex == 0)
        {
            if (e.Item.Selected || syncing) { using var accent = new SolidBrush(AppTheme.Ink(Teal)); e.Graphics.FillRectangle(accent, e.Bounds.Left, e.Bounds.Top, HeaderPixels(4), e.Bounds.Height); }
            UiGlyph.Draw(e.Graphics, peer.IsAndroid ? UiGlyph.Phone : UiGlyph.Computer, new(bounds.Left, bounds.Top, HeaderPixels(compact ? 28 : 32), bounds.Height), AppTheme.Ink(PrimaryText));
            int inset = HeaderPixels(compact ? 38 : 54);
            bounds.X += inset; bounds.Width = Math.Max(0, bounds.Width - inset);
        }
        else if (PrivateInternet && e.ColumnIndex == 1)
        {
            if (Version.TryParse(text, out var version)) text = version.ToString(3);
            if (syncing) { text += " → " + typeof(MainForm).Assembly.GetName().Version?.ToString(3); detail = UiText.Get("ConnectionConfirmationPending"); }
        }
        else if (e.ColumnIndex == 2)
        {
            if (syncing) text = ConnectionStageTitle(FleetBusy ? device!.State : connectedUpdateReport?.Stage ?? "preparing");
            else if (device is { Online: false } && !IsActiveDevice(peer)) text = UiText.Get("ConnectionOffline");
            if (device != null && fleetProgress.TryGetValue(DeviceKey(peer), out var tracker) && NeedsFleetProgressAnimation(device.State))
            {
                if (device.State == "checking" && device.Detail.Length > 0) text = device.Detail;
                detail = UpdateStepNumbers(tracker.Snapshot());
                if (device.State == "transferring" && device.Detail.Length > 0) detail += " · " + device.Detail;
            }
            else if (device is { State: "failed", Online: true }) detail = device.Detail;
            if (syncing)
            {
                var ring = new Rectangle(bounds.X, bounds.Y + bounds.Height / 2 - HeaderPixels(13), HeaderPixels(26), HeaderPixels(26));
                using var faded = new Pen(AppTheme.Line(Color.FromArgb(188, 228, 232)), HeaderPixels(3));
                using var active = new Pen(AppTheme.Ink(Teal), HeaderPixels(3));
                e.Graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
                float rotation = Environment.TickCount64 % 1200 * 360f / 1200;
                e.Graphics.DrawEllipse(faded, ring); e.Graphics.DrawArc(active, ring, rotation - 90, 230);
            }
            else
            {
                DrawDeviceDot(e.Graphics, new(bounds.X, bounds.Y + bounds.Height / 2 - HeaderPixels(7), HeaderPixels(14), HeaderPixels(14)),
                    IsActiveDevice(peer) ? ConnectionRouteAccent : device?.Online == true ? Teal : SecondaryText);
            }
            int inset = HeaderPixels(syncing ? 38 : 24); bounds.X += inset; bounds.Width = Math.Max(0, bounds.Width - inset);
        }
        using var titleFont = new Font("Segoe UI", compact ? 11.5f : 12.5f, e.ColumnIndex == 0 ? FontStyle.Bold : FontStyle.Regular);
        var flags = Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix | Forms.TextFormatFlags.EndEllipsis | Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.SingleLine;
        int lineHeight = HeaderPixels(24);
        int detailTop = bounds.Y + Math.Max(0, (bounds.Height - lineHeight * 2) / 2);
        var titleBounds = detail.Length == 0 ? bounds : new Rectangle(bounds.X, detailTop, bounds.Width, lineHeight);
        Forms.TextRenderer.DrawText(e.Graphics, text, titleFont, titleBounds, AppTheme.Ink(PrimaryText), flags);
        if (detail.Length > 0)
        {
            using var small = new Font("Segoe UI", 11.5f);
            Forms.TextRenderer.DrawText(e.Graphics, detail, small, new Rectangle(bounds.X, detailTop + lineHeight, bounds.Width, lineHeight), AppTheme.Ink(SecondaryText), flags);
        }
    }
}
