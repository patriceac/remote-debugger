using System.Drawing;
using System.IO;
using System.Reflection;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger.Lab;

internal sealed partial class LabForm
{
    private async Task ConnectionRedlineAsync()
    {
        string root = Path.Combine(output, "connection-presentation-fixture");
        UiCulture.Apply(System.Globalization.CultureInfo.GetCultureInfo("en"));
        if (scope is "update-rendering" or "update-spinner" or "connection-details") ThemePreference.Save(root, "dark");
        Vault.Save(Path.Combine(root, "internet.dpapi"), JsonSerializer.SerializeToUtf8Bytes(new InternetSettings("https://ui.invalid", SecurityId: Guid.NewGuid().ToString("N"), GroupId: new string('A', 64)), Json.Options));
        using var form = new MainForm(startAgent: false, dataRoot: root, loopbackOnly: true, languageOverride: "en");
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        T Get<T>(string name) => (T)typeof(MainForm).GetField(name, flags)!.GetValue(form)!;
        void Set(string name, object value) => typeof(MainForm).GetField(name, flags)!.SetValue(form, value);
        void Call(string name, params object?[] args) => typeof(MainForm).GetMethod(name, flags)!.Invoke(form, args);
        void Capture(string name)
        {
            using var bitmap = new Bitmap(form.ClientSize.Width, form.ClientSize.Height);
            using (var graphics = Graphics.FromImage(bitmap)) graphics.CopyFromScreen(form.PointToScreen(Point.Empty), Point.Empty, bitmap.Size);
            bitmap.Save(Path.Combine(output, name + ".png"));
        }
        void Require(bool ok, string id) { if (!ok) throw new IOException(id); Pass(id, id); }
        IEnumerable<Forms.Control> Children(Forms.Control parent) => parent.Controls.Cast<Forms.Control>().SelectMany(child => new[] { child }.Concat(Children(child)));
        Set("quitting", true);
        if (scope == "connection-details")
        {
            var display = Forms.Screen.AllScreens.FirstOrDefault(screen => !screen.Primary) ?? Forms.Screen.PrimaryScreen!;
            form.StartPosition = Forms.FormStartPosition.Manual;
            form.Location = display.WorkingArea.Location;
            form.Show();
            form.ClientSize = new(1672, 912);
        }
        else { form.Show(); form.Location = Point.Empty; }
        form.Activate(); await Task.Delay(150, stop.Token);
        Get<Forms.Timer>("renderTimer").Stop(); Get<Forms.Timer>("resourceRefreshTimer").Stop();
        try
        {
            var type = typeof(MainForm).GetNestedType("FleetDevice", BindingFlags.NonPublic)!;
            if (scope == "connection-details")
            {
                Set("isUpdateAdmin", true);
                var rail = Get<Forms.Panel>("rail");
                rail.Controls.Clear();
                Call("BuildRail");
                AppTheme.Apply(form);
                var mmfuster = new Peer("MMFUSTER", "127.0.0.3", 45832, new string('a', 64));
                var pixel = new Peer("Pixel 6 (Android)", "127.0.0.8", 45832, new string('f', 64), Platform: "android");
                var dorian = new Peer("PC-DORIAN", "127.0.0.5", 45832, new string('d', 64), "dorian-fixture");
                var bedo = new Peer("PC-BEDO", "127.0.0.4", 45832, new string('b', 64));
                var devices = new (Peer Peer, string Version, bool Online)[]
                {
                    (mmfuster, "0.6.92.0", false),
                    (new("P10P Patrice (Android)", "127.0.0.7", 45832, new string('c', 64), Platform: "android"), "", true),
                    (bedo, "0.6.65.0", true),
                    (dorian, "0.6.38.0", false),
                    (new("PC-YOLANDE", "127.0.0.6", 45832, new string('e', 64)), "0.6.65.0", false),
                    (pixel, "", false)
                };
                foreach (var device in devices)
                {
                    var state = !device.Online ? "offline" : device.Peer.IsAndroid ? "phone" : "available";
                    var record = Activator.CreateInstance(type, device.Peer, device.Version, "", device.Online, state, 0, "")!;
                    if (device.Peer == mmfuster)
                    {
                        type.GetProperty("LastSeenUtc")!.SetValue(record, DateTimeOffset.UtcNow.AddMinutes(-12));
                        type.GetProperty("LastConnectionUtc")!.SetValue(record, new DateTimeOffset(DateTime.Today.AddDays(-1).AddHours(18).AddMinutes(42)).ToUniversalTime());
                        type.GetProperty("LastRoute")!.SetValue(record, "Direct LAN");
                    }
                    Call("RecordDevice", record, null);
                }

                var clock = new ConnectionPreviewClock { Now = DateTimeOffset.UtcNow.AddMinutes(-3) };
                var log = new IncidentLog(root, clock);
                // A legacy report names a support address, while discovery can display the LAN address.
                log.Record("connection_lost", new(dorian.SupportId, "controller", "test", SigningIn: true), incident: true);
                clock.Now = clock.Now.AddMinutes(1);
                log.Record("route_failed", new(dorian.Host, "controller", "test", Route: "Direct LAN",
                    PeerFingerprint: dorian.Fingerprint), "timeout", incident: true);
                clock.Now = DateTimeOffset.UtcNow;
                log.Record("connection_lost", new(dorian.Host, "controller", "test", PeerFingerprint: bedo.Fingerprint),
                    "access_denied", incident: true);

                Get<PageSwitcher>("rolePages").SelectedIndex = 1;
                foreach (string name in new[] { "controllerNavCaption", "navConnection", "navScreen", "navFiles" })
                    Get<Forms.Control>(name).Visible = true;
                Get<Forms.Control>("roleController").Enabled = true;
                Call("RefreshAdvancedTools", true);
                Call("SelectControllerPage", 0);
                var list = Get<RememberedListView>("peers");
                Forms.Control Control(string name) => form.Controls.Find(name, true).Single();
                void Select(Peer peer)
                {
                    list.SelectedIndices.Clear();
                    list.Items.Cast<Forms.ListViewItem>().Single(item => Equals(item.Tag, peer)).Selected = true;
                    Call("SelectPeerFromList");
                    Call("RefreshControllerControls");
                    list.Focus();
                }
                void CaptureShell(string name)
                {
                    var shell = Get<Forms.Control>("shell");
                    using var bitmap = new Bitmap(shell.ClientSize.Width, shell.ClientSize.Height);
                    shell.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                    bitmap.Save(Path.Combine(output, name + ".png"));
                }
                Select(mmfuster);
                await Task.Yield();
                CaptureShell("connection-offline-pc");
                Require(Get<Forms.Control>("peerViewport").Top == Control("connectionToolbar").Bottom &&
                    Control("pair").Text == UiText.Get("ConnectionRetry") && Control("deviceActions").Visible &&
                    Control("lastSeen").Visible && Control("lastConnection").Visible && Control("currentRoute").Text == "Direct LAN" &&
                    Control("currentRouteLabel").Text == UiText.Get("ConnectionLastRoute") && !Control("connectionErrorsContent").Visible,
                    "connection.offline_retry_and_history");
                var fullClient = form.ClientSize;
                form.Size = new(1060, 720);
                Select(pixel);
                await Task.Yield();
                CaptureShell("connection-compact-phone");
                Require(list.Columns[1].Width == 0 && Control("selectedPeerName").Text == "Pixel 6" &&
                    !Control("lastSeen").Visible && !Control("currentRoute").Visible &&
                    Control("connectionFormState").Text == UiText.Get("ConnectionSharePhone"), "connection.compact_phone");
                var settingsButton = (Forms.Button)Control("connectionSettingsToggle");
                settingsButton.PerformClick();
                Require(Control("connectionSettings").Visible && !Control("wakeSection").Visible &&
                    !Control("wakePc").Visible && !Control("configureWake").Visible, "connection.no_phone_wake_controls");
                settingsButton.PerformClick();
                form.ClientSize = fullClient;
                Select(dorian);

                var collapsed = Get<WorkspaceButton>("navAdvancedTools");
                var processes = Get<WorkspaceButton>("navProcesses");
                var nested = Get<WorkspaceButton>("navDiagnostics");
                Require(collapsed.Visible && !processes.Visible && !nested.Visible && collapsed.TrailingGlyph == UiGlyph.Right,
                    "connection.advanced_tools_collapsed");
                collapsed.PerformClick();
                Require(processes.Visible && nested.Visible && processes.Top > collapsed.Top && nested.Top > processes.Top &&
                    processes.Padding.Left == nested.Padding.Left && nested.Padding.Left > collapsed.Padding.Left &&
                    collapsed.TrailingGlyph == UiGlyph.Down, "connection.advanced_tools_nested");
                var route = new RemoteClient(new Connection(dorian.SupportId, dorian.Port, dorian.Fingerprint, "fixture-token"),
                    (_, _) => throw new IOException("The appearance fixture never opens a network connection."));
                var routeName = typeof(RemoteClient).GetProperty("HeartbeatRouteName", flags)!;
                routeName.SetValue(route, "Relay");
                Set("client", route); Set("supportSession", true); Set("heartbeatHealthy", true);
                Call("RefreshControllerControls"); Call("UpdateHeader"); Call("RefreshFooter");

                await WaitWorkflowAsync(() => Task.FromResult(Control("connectionError0").Text == "Direct LAN connection timed out" &&
                    Control("connectionError1").Text == "Session interrupted during sign-in"), 5);
                var errorsButton = (Forms.Button)Control("connectionErrorsToggle");
                Require(errorsButton.Visible && !Control("connectionError0").Visible, "connection.past_errors_collapsed");
                errorsButton.PerformClick();
                Require(Control("currentRoute").Text == "Relay" && !Get<Forms.Control>("connectionSettings").Visible &&
                    Control("connectionError1").Visible && Get<Forms.Label>("selectedPeerAddress").Text == "Connected" &&
                    !Get<Forms.Control>("headerCharts").Visible, "connection.live_route_and_recent_errors");
                CaptureShell("connection-advanced-tools");

                Set("heartbeatHealthy", false);
                processes.PerformClick();
                Require(Get<PageSwitcher>("controllerPages").SelectedIndex == 2 && Get<Forms.Control>("processList").Visible,
                    "connection.nested_processes_opens_workspace");
                collapsed.PerformClick();
                Require(collapsed.Selected && !processes.Visible && !nested.Visible,
                    "connection.collapsed_group_marks_active_processes");
                collapsed.PerformClick();
                Set("heartbeatHealthy", true);
                nested.PerformClick();
                Require(Get<PageSwitcher>("controllerPages").SelectedIndex == 4 && Get<Forms.Button>("executeButton").Enabled,
                    "connection.nested_diagnostics_opens_workspace");
                Call("SelectControllerPage", 0);
                routeName.SetValue(route, "Direct LAN");
                Call("RefreshControllerControls");
                Require(Control("currentRoute").Text == "Direct LAN" && Control("connectionError0").Visible, "connection.route_changes_without_clearing_history");
                form.Size = new(1060, 720);
                var inspector = (Forms.Panel)Control("connectionInspector");
                Require(!inspector.HorizontalScroll.Visible &&
                    inspector.RectangleToScreen(inspector.ClientRectangle).Contains(Control("connectionErrorAge0").RectangleToScreen(Control("connectionErrorAge0").ClientRectangle)),
                    "connection.recent_errors_fit_compact_inspector");
                Set("client", null!); Set("supportSession", false); Set("heartbeatHealthy", false);
                Call("RefreshControllerControls");
                Require(!Control("currentRoute").Visible, "connection.disconnected_has_no_route");
                Select(bedo);
                await WaitWorkflowAsync(() => Task.FromResult(Control("connectionError0").Text == "Support session access denied"), 5);
                Require(!Control("connectionError0").Visible, "connection.collapses_errors_for_new_peer");
                errorsButton.PerformClick();
                Require(Control("connectionError0").Visible && !Control("connectionError1").Visible, "connection.history_isolated_by_peer");
                await FinishAsync();
                Close();
                return;
            }
            var first = new Peer("PC-BEDO", "127.0.0.2", 45832, new string('c', 64));
            var selected = new Peer("PC-YOLANDE", "127.0.0.3", 45832, new string('d', 64));
            foreach (var peer in new[] { first, selected }) Call("RecordDevice", Activator.CreateInstance(type, peer, peer == first ? "0.5.0.0" : "0.5.4.0", "", false, "offline", 0, ""), null);
            // Presentation fixture only; no enrolled controller credentials or network session.
            Set("isUpdateAdmin", true); Get<PageSwitcher>("rolePages").SelectedIndex = 1;
            foreach (string name in new[] { "controllerNavCaption", "navConnection", "navScreen", "navFiles" }) Get<Forms.Control>(name).Visible = true;
            Call("RefreshAdvancedTools", true);
            Get<Forms.Control>("roleController").Enabled = true; Call("SelectControllerPage", 0);
            Get<RememberedListView>("peers").Items[1].Selected = true; Call("SelectPeerFromList");
            if (scope == "sign-in")
            {
                var record = Activator.CreateInstance(type, selected, "0.9.50", "", true, "current", 0, "")!;
                type.GetProperty("SignInReady", flags)!.SetValue(record, true);
                Call("RecordDevice", record, null);
                Call("RefreshControllerControls");
                await Task.Delay(150, stop.Token);
                var connect = Get<Forms.Button>("pairButton");
                Require(connect.Visible && connect.Enabled && connect.Text == UiText.Get("ConnectionConnectSignIn") &&
                    Get<Forms.Label>("connectionState").Text == UiText.Get("ConnectionSignInReady"), "connection.sign_in_ready");
                using var bitmap = new Bitmap(form.Width, form.Height);
                form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, form.Size));
                bitmap.Save(Path.Combine(output, "sign-in.png"));
                await FinishAsync(); Close(); return;
            }
            if (scope == "update-spinner")
            {
                var list = Get<RememberedListView>("peers");
                Forms.ListViewItem SelectedRow() => list.Items.Cast<Forms.ListViewItem>().Single(item => Equals(item.Tag, selected));
                foreach (bool fleetUpdate in new[] { false, true })
                {
                    string route = fleetUpdate ? "update-all" : "connect";
                    using var batch = new CancellationTokenSource();
                    Set("fleetLifetime", fleetUpdate ? batch : null!);
                    Set("pairingBusy", !fleetUpdate); Set("synchronizingAgent", !fleetUpdate);
                    var report = new AgentUpdateProgress("finalizing", 1, 1);
                    if (fleetUpdate) Call("RecordDevice", Activator.CreateInstance(type, selected, "0.5.4.0", "", true, report.Stage, 0, ""), report);
                    else Call("ShowUpdateProgress", report);
                    Call("RefreshControllerControls");
                    await Task.Delay(150, stop.Token);
                    Require(SelectedRow().SubItems[2].Text == UiText.Reconnecting, "connection.reconnecting_" + route);
                    var cell = SelectedRow().SubItems[2].Bounds;
                    cell.Width = Math.Min(cell.Width, 60 * list.DeviceDpi / 96);
                    string Frame(int number)
                    {
                        string file = Path.Combine(output, $"update-spinner-{route}-{number}.png");
                        using var bitmap = new Bitmap(list.Width, list.Height);
                        list.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                        using var crop = bitmap.Clone(cell, bitmap.PixelFormat);
                        crop.Save(file);
                        return file;
                    }
                    string firstFrame = Frame(1);
                    int repaints = 0;
                    void TrackRepaint(object? sender, Forms.DrawListViewSubItemEventArgs e)
                    {
                        if (e.ColumnIndex == 2 && Equals(e.Item?.Tag, selected)) repaints++;
                    }
                    list.DrawSubItem += TrackRepaint;
                    await Task.Delay(160, stop.Token);
                    list.DrawSubItem -= TrackRepaint;
                    Require(repaints > 0, "connection.spinner_repaints_" + route);
                    Require(!File.ReadAllBytes(firstFrame).SequenceEqual(File.ReadAllBytes(Frame(2))), "connection.spinner_rotates_" + route);
                    if (fleetUpdate)
                    {
                        foreach (var display in Forms.Screen.AllScreens)
                        {
                            form.Location = display.WorkingArea.Location;
                            form.ClientSize = new(display.WorkingArea.Width - 24, form.ClientSize.Height);
                            await Task.Delay(160, stop.Token);
                            Call("RefreshControllerControls");
                            using var bitmap = new Bitmap(list.Width, list.Height);
                            list.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                            using var row = bitmap.Clone(Rectangle.Intersect(SelectedRow().Bounds, list.ClientRectangle), bitmap.PixelFormat);
                            row.Save(Path.Combine(output, $"confirmation-pending-{list.DeviceDpi}dpi.png"));
                        }
                    }
                    Set("fleetLifetime", null!); Set("pairingBusy", false); Set("synchronizingAgent", false);
                    Call("RecordDevice", Activator.CreateInstance(type, selected, "0.5.9.0", "", true, "current", 100, ""), null);
                    Call("RefreshControllerControls");
                    Require(SelectedRow().SubItems[2].Text == UiText.ClientUpToDate, "connection.reconnect_completed_" + route);
                    Require(!Get<Forms.Timer>("peerActivityTimer").Enabled, "connection.spinner_stops_" + route);
                }
                await FinishAsync();
                Close();
                return;
            }
            var toggle = Get<WorkspaceButton>("connectionSettingsToggle");
            foreach (var size in new[] { new Size(1586, 992), new Size(1280, 860), new Size(1060, 720) })
            {
                if (scope == "update-rendering" && size.Width == 1280) continue;
                if (size.Width == 1586) form.ClientSize = new(1586, 960); else form.Size = size;
                Set("pairingBusy", false); Set("synchronizingAgent", false); Get<Forms.Control>("updateProgressArea").Visible = false;
                Call("RefreshControllerControls"); Call("UpdateHeader");
                if (!Get<Forms.Control>("connectionSettings").Visible) toggle.PerformClick();
                var viewport = (Forms.Panel)form.Controls.Find("connectionInspector", true).Single();
                viewport.AutoScrollPosition = Point.Empty;
                if (scope == "update-rendering")
                {
                    // Native rendering with replayed agent reports. Exercise each production
                    // progress handler separately; this does not claim a network update.
                    var timeline = Get<UpdateTimeline>("updateTimeline");
                    foreach (string route in new[] { "connect", "update-all" })
                    {
                        using var batch = new CancellationTokenSource();
                        Set("fleetLifetime", route == "update-all" ? batch : null!);
                        Set("pairingBusy", route == "connect"); Set("synchronizingAgent", route == "connect");
                        Get<Forms.Control>("updateProgressArea").Visible = false;
                        if (route == "connect") Call("ShowUpdateProgress", new AgentUpdateProgress("idle", 0, 0));
                        else Call("RecordDevice", Activator.CreateInstance(type, selected, "0.5.4.0", "", true, "hashing", 0, ""), null);
                        var timing = new UpdateProgressTracker(new Dictionary<string, double> { ["restart"] = 8, ["reconnect"] = 12 }, new ConnectionPreviewClock());
                        if (route == "connect") Set("connectedUpdateProgress", timing);
                        else Get<Dictionary<string, UpdateProgressTracker>>("fleetProgress")[selected.Fingerprint] = timing;
                        string[] stages = ["preparing", "transferring", "verifying", "restarting", "finalizing"];
                        foreach (string stage in stages)
                        {
                            var report = new AgentUpdateProgress(stage, 5 * 1024 * 1024, 10 * 1024 * 1024);
                            if (route == "connect") Call("ShowUpdateProgress", report);
                            else Call("RecordDevice", Activator.CreateInstance(type, selected, "0.5.4.0", "", true, stage, report.TransferPercent, "5.0/10.0 MiB"), report);
                            Call("RefreshControllerControls"); Call("UpdateHeader");
                            viewport.AutoScrollPosition = Point.Empty;
                            if (size.Width < 1586) viewport.ScrollControlIntoView(timeline);
                            await Task.Delay(150, stop.Token);
                            string sample = route + "-" + stage + "-" + size.Width;
                            Capture("update-map-" + sample);
                            Require(timeline.Visible && viewport.RectangleToScreen(viewport.ClientRectangle).Contains(timeline.RectangleToScreen(timeline.ClientRectangle)), "connection.map_visible_" + sample);
                            int activeStep = Array.IndexOf(stages, stage);
                            var expectedStates = Enumerable.Range(0, UpdateTimeline.StepCount).Select(i => UiText.Get(i < activeStep ? "ConnectionComplete" : i == activeStep ? "ConnectionInProgress" : "ConnectionPending"));
                            var entries = timeline.AccessibleName!.Split("; ").Select(entry => entry.Split(": ", 2)).ToArray();
                            Require(entries.Select(entry => entry[1].Split(" · ")[0]).SequenceEqual(expectedStates), "connection.map_step_states_" + sample);
                            if (stage == "restarting") Require(entries[3][1] == "In progress · 0:08 left" && entries[4][1] == "Pending · 0:12", "connection.separate_etas_" + sample);
                            if (stage == "finalizing") Require(entries[3][1] == "Complete" && entries[4][1] == "In progress · 0:12 left", "connection.reconnect_eta_" + sample);
                            using var textGraphics = timeline.CreateGraphics();
                            using var titleFont = UpdateTimeline.TextFont(12.5f, timeline.DeviceDpi);
                            using var detailFont = UpdateTimeline.TextFont(11, timeline.DeviceDpi);
                            float dpiScale = timeline.DeviceDpi / 96f;
                            var textFlags = Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix | Forms.TextFormatFlags.SingleLine;
                            Require(entries.All(entry => entry.Select((text, index) => Forms.TextRenderer.MeasureText(textGraphics, text, index == 0 ? titleFont : detailFont, new Size(int.MaxValue, int.MaxValue), textFlags))
                                .Select((measured, index) => measured.Width <= timeline.Width - (int)(60 * dpiScale) && measured.Height <= (int)((index == 0 ? 25 : 22) * dpiScale)).All(fits => fits)), "connection.text_fits_" + sample);
                            using var pixels = new Bitmap(timeline.Width, timeline.Height);
                            using (var graphics = Graphics.FromImage(pixels)) graphics.CopyFromScreen(timeline.PointToScreen(Point.Empty), Point.Empty, pixels.Size);
                            int scale = Math.Max(1, timeline.DeviceDpi / 96), painted = 0;
                            for (int y = 36 * scale; y < Math.Min(170 * scale, pixels.Height); y++)
                            {
                                var pixel = pixels.GetPixel(22 * scale, y);
                                if (pixel.ToArgb() != timeline.BackColor.ToArgb()) painted++;
                            }
                            Require(painted > 60 * scale, "connection.map_painted_" + sample);
                        }
                        if (route == "update-all")
                        {
                            var list = Get<RememberedListView>("peers");
                            list.SelectedIndices.Clear(); list.Items[0].Selected = true; Call("SelectPeerFromList");
                            Require(Get<Peer>("selectedPeer") == first && !timeline.Visible, "connection.map_follows_selection_" + size.Width);
                            list.SelectedIndices.Clear(); list.Items[1].Selected = true; Call("SelectPeerFromList");
                            Require(Get<Peer>("selectedPeer") == selected && timeline.Visible, "connection.map_restored_on_reselection_" + size.Width);
                            Call("RecordDevice", Activator.CreateInstance(type, selected, "0.5.9.0", "", true, "current", 100, ""), null);
                            Require(!timeline.Visible, "connection.map_cleared_on_completion_" + size.Width);
                        }
                        Set("fleetLifetime", null!);
                    }
                    continue;
                }
                Get<Forms.Label>("footerRight").Text = "Design preview · simulated devices";
                await Task.Delay(100, stop.Token); Capture("connection-idle-" + size.Width);
                File.WriteAllText(Path.Combine(output, "connection-layout-" + size.Width + ".json"), JsonSerializer.Serialize(Children(form).Select(control => new { control.Name, Parent = control.Parent?.Name, Type = control.GetType().Name, control.Bounds, control.Visible }), new JsonSerializerOptions { WriteIndented = true }));
                Require(viewport.HorizontalScroll.Visible == false, "connection.no_horizontal_scroll_" + size.Width);
                var navigation = Get<Forms.Button>("navAdvancedTools");
                Require(navigation.Parent!.RectangleToScreen(navigation.Parent.ClientRectangle).Contains(navigation.RectangleToScreen(navigation.ClientRectangle)),
                    "connection.sidebar_navigation_visible_" + size.Width);
                var toolbar = form.Controls.Find("connectionToolbar", true).Single();
                var tableHeader = form.Controls.Find("computerTableHeader", true).Single();
                Require(tableHeader.RectangleToScreen(tableHeader.ClientRectangle).Top >= toolbar.RectangleToScreen(toolbar.ClientRectangle).Bottom,
                    "connection.table_header_below_toolbar_" + size.Width);
                Require(new[] { Get<Forms.Button>("discoverButton"), Get<Forms.Button>("updateAllDevices") }.All(button =>
                    toolbar.RectangleToScreen(toolbar.ClientRectangle).Contains(button.RectangleToScreen(button.ClientRectangle))),
                    "connection.toolbar_buttons_visible_" + size.Width);
                toggle.PerformClick(); Require(!Get<Forms.Control>("connectionSettings").Visible, "connection.settings_collapse_" + size.Width);
                toggle.PerformClick(); Require(Get<Forms.Control>("connectionSettings").Visible, "connection.settings_expand_" + size.Width);
                Set("pairingBusy", true); Set("synchronizingAgent", true);
                // Presentation fixture only: completed steps are explicit synthetic reports; no claim of a live update.
                foreach (string stage in new[] { "idle", "transferring", "verifying", "restarting" }) Call("ShowUpdateProgress", new AgentUpdateProgress(stage, 0, 0));
                Call("RefreshControllerControls"); Call("UpdateHeader"); viewport.AutoScrollPosition = Point.Empty;
                await Task.Delay(100, stop.Token); Capture("connection-sync-" + size.Width);
                Require(Get<Forms.Label>("updateRemaining").Text == "—", "connection.no_fabricated_eta_" + size.Width);
                Require(!Get<Forms.Button>("configureWake").Enabled, "connection.wake_disabled_during_sync_" + size.Width);
                if (size.Width == 1586)
                {
                    var clock = new ConnectionPreviewClock();
                    var tracker = new UpdateProgressTracker(new Dictionary<string, double> { ["restart"] = 75 }, clock);
                    foreach (string stage in new[] { "preparing", "transferring", "verifying", "restarting" }) tracker.Report(stage);
                    clock.Seconds = 51; Set("connectedUpdateProgress", tracker); Call("RefreshUpdateProgress");
                    Require(Get<Forms.Label>("updateRemaining").Text == "0:24", "connection.known_timing_estimate");
                    Get<Forms.Label>("footerRight").Text = "Design preview · simulated update";
                    await Task.Delay(100, stop.Token); Capture("connection-reference");
                    File.WriteAllText(Path.Combine(output, "connection-layout.json"), JsonSerializer.Serialize(Children(form).Select(control => new { control.Name, Type = control.GetType().Name, control.Bounds, control.Visible, Preferred = control.PreferredSize }), new JsonSerializerOptions { WriteIndented = true }));
                    Require(!viewport.VerticalScroll.Visible, "connection.reference_fits_without_scrolling");
                }
                viewport.ScrollControlIntoView(Get<Forms.Button>("configureWake")); await Task.Delay(50, stop.Token); Capture("connection-settings-" + size.Width);
                Require(viewport.RectangleToScreen(viewport.ClientRectangle).Contains(Get<Forms.Button>("configureWake").RectangleToScreen(Get<Forms.Button>("configureWake").ClientRectangle)), "connection.settings_reachable_" + size.Width);
                Set("pairingBusy", false); Set("synchronizingAgent", false); Call("RefreshControllerControls");
                Require(Get<Forms.Button>("pairButton").Visible && Get<Forms.Label>("connectionState").Visible,
                    "connection.interrupted_update_keeps_retry_and_error_" + size.Width);
                if (size.Width == 1586)
                {
                    Get<Forms.Control>("updateProgressArea").Visible = false; Call("RefreshControllerControls"); Call("UpdateHeader"); viewport.AutoScrollPosition = Point.Empty;
                    Get<Forms.Label>("footerRight").Text = "Design preview · simulated devices";
                    using var dialog = new WakeSettingsForm(selected.Name, null);
                    using var captureTimer = new Forms.Timer { Interval = 250 };
                    bool modalFits = false;
                    captureTimer.Tick += (_, _) =>
                    {
                        captureTimer.Stop(); Capture("wake-modal-reference");
                        var body = (Forms.Panel)dialog.Controls.Find("wakeSettingsBody", true).Single();
                        var help = dialog.Controls.Find("wakeHelp", true).Single();
                        modalFits = dialog.ClientSize.Height == 726 && !body.VerticalScroll.Visible
                            && dialog.Controls.Find("wakeSender", true).Length == 0
                            && body.RectangleToScreen(body.ClientRectangle).Contains(help.RectangleToScreen(help.ClientRectangle))
                            && help.Height >= help.GetPreferredSize(new(help.Width, 0)).Height;
                        dialog.DialogResult = Forms.DialogResult.Cancel; dialog.Close();
                    };
                    captureTimer.Start(); dialog.ShowModal(form);
                    Require(modalFits, "connection.wake_reference_help_fully_visible");
                }
            }
        }
        finally { form.Close(); }
        await FinishAsync();
    }

    private sealed class ConnectionPreviewClock : TimeProvider
    {
        internal long Seconds { get; set; }
        internal DateTimeOffset Now { get; set; } = DateTimeOffset.UtcNow;
        public override long TimestampFrequency => 1;
        public override long GetTimestamp() => Seconds;
        public override DateTimeOffset GetUtcNow() => Now;
    }
}
