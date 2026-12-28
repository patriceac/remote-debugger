using System.Drawing;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger.Lab;

internal sealed partial class LabForm
{
    private async Task UiRefinementsAsync(bool redlineOnly = false)
    {
        string root = Path.Combine(output, "ui-fixture");
        UiCulture.Apply(System.Globalization.CultureInfo.GetCultureInfo("en"));
        Vault.Save(Path.Combine(root, "internet.dpapi"), JsonSerializer.SerializeToUtf8Bytes(new InternetSettings("https://ui.invalid", SecurityId: Guid.NewGuid().ToString("N"), GroupId: new string('A', 64)), Json.Options));
        TableLayoutStore.Save(root, "peers", [new("name", 210, 0), new("version", 94, 2), new("state", 354, 1), new("progress", 380, 3)]);
        if (scope is "startup" or "toolbar" or "fullscreen-autohide") ThemePreference.Save(root, "dark");
        if (scope == "fullscreen-tray") WindowPlacementStore.Save(root, new(30, 30, 1060, 720), true);
        using var form = new MainForm(startAgent: false, dataRoot: root, loopbackOnly: true, languageOverride: "en", startInTray: scope == "fullscreen-tray");
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        FieldInfo Field(string name) => typeof(MainForm).GetField(name, flags)!;
        T Get<T>(string name) => (T)Field(name).GetValue(form)!;
        void Set(string name, object value) => Field(name).SetValue(form, value);
        void Call(string name, params object?[] arguments) => typeof(MainForm).GetMethod(name, flags)!.Invoke(form, arguments);
        Rectangle Bounds(string name) => form.RectangleToClient(Get<Forms.Control>(name).RectangleToScreen(Get<Forms.Control>(name).ClientRectangle));
        void Require(bool condition, string id, object? evidence = null)
        {
            if (!condition) throw new IOException(id + ": " + JsonSerializer.Serialize(evidence));
            Pass(id, id, evidence);
        }
        void Capture(string name)
        {
            using var bitmap = new Bitmap(form.Width, form.Height);
            if (scope == "fullscreen-autohide")
            {
                using var graphics = Graphics.FromImage(bitmap);
                graphics.CopyFromScreen(form.Location, Point.Empty, form.Size);
            }
            else form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, form.Size));
            bitmap.Save(Path.Combine(output, name + ".png"));
        }
        void HeaderFits(string sample)
        {
            var title = Bounds("headerTitle"); var subtitle = Bounds("headerSubtitle");
            Require(title.Bottom < subtitle.Top && Bounds("header").Contains(subtitle) &&
                subtitle.Height >= Get<Forms.Control>("headerSubtitle").PreferredSize.Height,
                "ui.header_text_fits_" + sample, new { title, subtitle, dpi = form.DeviceDpi });
        }
        // Keep this a presentation fixture: no listener, discovery, pairing or live session.
        Set("quitting", true);
        if (scope == "startup")
        {
            form.StartPosition = Forms.FormStartPosition.Manual; form.Bounds = new(30, 30, 1060, 720);
            var area = form.Bounds;
            bool hiddenAtShown = false;
            form.Shown += (_, _) =>
            {
                hiddenAtShown = form.Opacity == 0;
                Get<Forms.Timer>("renderTimer").Stop(); Get<Forms.Timer>("resourceRefreshTimer").Stop();
                Set("isUpdateAdmin", true); Get<PageSwitcher>("rolePages").SelectedIndex = 1;
                foreach (string name in new[] { "controllerNavCaption", "navConnection", "navScreen", "navFiles" }) Get<Forms.Control>(name).Visible = true;
                Call("RefreshAdvancedTools", true);
                Get<Forms.Control>("roleController").Enabled = true;
                Call("SelectControllerPage", 0);
            };
            var frames = new List<(long Milliseconds, Bitmap Image)>();
            var started = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            var startupElapsed = Stopwatch.StartNew();
            // Sample the composed desktop concurrently, including while the UI thread is busy starting.
            var capture = Task.Run(async () =>
            {
                for (int i = 0; i < 24; i++)
                {
                    var bitmap = new Bitmap(area.Width, area.Height);
                    using (var graphics = Graphics.FromImage(bitmap)) graphics.CopyFromScreen(area.Location, Point.Empty, area.Size);
                    frames.Add((startupElapsed.ElapsedMilliseconds, bitmap)); started.TrySetResult();
                    await Task.Delay(16);
                }
            });
            try
            {
                await Task.WhenAny(started.Task, capture); form.Show(); form.Activate();
                await capture;
                await Task.Delay(100, stop.Token);
                Require(hiddenAtShown, "ui.startup_hidden_until_ready");
                Require(form.Visible && form.Opacity == 1, "ui.startup_revealed");
                for (int i = 0; i < frames.Count; i++) frames[i].Image.Save(Path.Combine(output, $"startup-{i:00}-{frames[i].Milliseconds}ms.png"));
                using var settled = new Bitmap(area.Width, area.Height);
                using (var graphics = Graphics.FromImage(settled)) graphics.CopyFromScreen(area.Location, Point.Empty, area.Size);
                settled.Save(Path.Combine(output, "startup-settled.png"));
                await FinishAsync(); return;
            }
            finally { foreach (var frame in frames) frame.Image.Dispose(); form.Close(); }
        }
        form.Show(); form.Activate();
        await Task.Delay(150, stop.Token); // Let the deferred Shown event select the initial role.
        Get<Forms.Timer>("renderTimer").Stop(); Get<Forms.Timer>("resourceRefreshTimer").Stop();
        if (scope == "fullscreen-tray")
        {
            Call("RestoreFromTray"); await Task.Delay(150, stop.Token);
            Require(form.IsHandleCreated && form.Created && form.Visible && form.WindowState == Forms.FormWindowState.Maximized,
                "ui.fullscreen_tray_restores_created", new { form.Created, form.IsHandleCreated, form.Visible, form.WindowState });
            Require(form.RestoreBounds == new Rectangle(30, 30, 1060, 720), "ui.fullscreen_tray_preserves_bounds", form.RestoreBounds);
        }
        // Select synthetic presentation state directly; this fixture has no enrolled controller credentials.
        Set("isUpdateAdmin", true); Get<PageSwitcher>("rolePages").SelectedIndex = 1;
        if (scope == "toolbar") { Get<Forms.Panel>("rail").Controls.Clear(); Call("BuildRail", "en"); }
        foreach (string name in new[] { "controllerNavCaption", "navConnection", "navScreen", "navFiles" }) Get<Forms.Control>(name).Visible = true;
        Call("RefreshAdvancedTools", true);
        Get<Forms.Control>("roleController").Enabled = true;
        try
        {
            if (scope == "restart-sign-in")
            {
                Set("supportSession", true);
                Call("SelectControllerPage", 1);
                var instruction = Get<Forms.Label>("footerLeft");
                var route = Get<Forms.Label>("streamStatus");
                var input = Get<Forms.Label>("inputStatus");
                string message = UiText.WindowsNeedsSignInOrUnlock;
                route.Text = "Direct LAN · H.264";
                Set("selectingSignInField", true);
                Set("restartSignInInstruction", (Func<string>)(() => message));
                Call("UpdatePrivateAgentState");
                Call("RefreshFooter");
                Require(instruction.Visible && instruction.Text == message && route.Visible && route.Text.StartsWith("Direct LAN", StringComparison.Ordinal),
                    "ui.restart_sign_in_shows_instruction_and_route");
                Capture("restart-sign-in-footer");
                Set("selectingSignInField", false);
                Call("RefreshFooter");
                var cells = Get<Forms.TableLayoutPanel>("footerContent");
                Require(instruction.Parent == null && cells.GetControlFromPosition(0, 0) == route && cells.GetControlFromPosition(1, 0) == input,
                    "ui.restart_sign_in_restores_viewer_footer");
                await FinishAsync(); return;
            }
            if (scope == "device-keys")
            {
                Call("SelectControllerPage", 0);
                var list = Get<RememberedListView>("peers");
                var devices = Get<Dictionary<string, MainForm.FleetDevice>>("fleet");
                for (int i = 0; i < 40; i++)
                {
                    var pc = new Peer($"Test {i:00}", i == 39 ? "" : $"127.0.0.{i + 1}", 45832, Safety.Hash($"Test {i}"));
                    devices[pc.Fingerprint] = new(pc, Online: pc.HasEndpoint, State: pc.HasEndpoint ? "current" : "offline");
                }
                Call("RenderPeers");
                int clicks = 0;
                Get<Forms.Button>("pairButton").Click += (_, _) => clicks++;
                var roles = Get<PageSwitcher>("rolePages");
                roles.SelectedIndex = 0;
                Get<Forms.Control>("roleController").Focus();
                roles.SelectedIndex = 1;
                Require(list.Focused, "ui.device_focus_on_take_control");
                Get<Forms.Control>("discoverButton").Focus();
                Call("RenderPeers");
                Require(!list.Focused, "ui.device_refresh_preserves_other_focus");
                Call("HideToTray"); Call("RestoreFromTray");
                Require(list.Focused, "ui.device_focus_on_restore");
                Require(Key(Forms.Keys.Home) == 0, "ui.device_keys_without_click");
                int Key(Forms.Keys key)
                {
                    SendMessage(list.Handle, 0x100, (IntPtr)key, (IntPtr)1); // WM_KEYDOWN, only in this fixture
                    if (!list.Focused || list.SelectedItems.Count != 1 || list.FocusedItem != list.SelectedItems[0] ||
                        Get<Peer>("selectedPeer") != list.FocusedItem.Tag as Peer) throw new IOException($"Selection lost on {key}");
                    return list.FocusedItem.Index;
                }
                Require(Key(Forms.Keys.Down) == 1 && Key(Forms.Keys.Down) == 2 && Key(Forms.Keys.Up) == 1, "ui.device_arrows");
                Call("RenderPeers");
                Require(Key(Forms.Keys.Down) == 2, "ui.device_navigation_after_refresh");
                Require(Key(Forms.Keys.End) == 39 && Key(Forms.Keys.Enter) == 39 && clicks == 0, "ui.device_offline_no_connect");
                Require(Key(Forms.Keys.Home) == 0, "ui.device_home");
                Require(Key(Forms.Keys.PageDown) > 1 && Key(Forms.Keys.PageUp) == 0, "ui.device_pages");
                Require(Key(Forms.Keys.Enter) == 0 && clicks == 1, "ui.device_enter_connects_once");
                Key(Forms.Keys.Down);
                var chosen = Get<Peer>("selectedPeer");
                roles.SelectedIndex = 0;
                Call("ClearComputerSelection"); Call("RenderPeers");
                roles.SelectedIndex = 1;
                Require(list.Focused && list.FocusedItem?.Tag as Peer == chosen && Key(Forms.Keys.Enter) == 1 && clicks == 2,
                    "ui.device_reopen_enter");

                roles.SelectedIndex = 0;
                devices.Remove(chosen.Fingerprint);
                var replacement = chosen with { Fingerprint = Safety.Hash("replacement") };
                devices[replacement.Fingerprint] = new(replacement, Online: true);
                Call("ClearComputerSelection"); Call("RenderPeers");
                roles.SelectedIndex = 1;
                SendMessage(list.Handle, 0x100, (IntPtr)Forms.Keys.Enter, (IntPtr)1);
                Require(list.SelectedItems.Count == 0 && clicks == 2, "ui.device_reused_name_and_address_ignored");

                var moved = chosen with { Name = "ZZZ renamed", Host = "127.0.0.99" };
                devices[chosen.Fingerprint] = new(moved);
                Get<FleetComputerStore>("computerStore").Save(devices.Values);
                using var reopened = new MainForm(startAgent: false, dataRoot: root, loopbackOnly: true, languageOverride: "en");
                Field("quitting").SetValue(reopened, true);
                reopened.Show(); await Task.Delay(150, stop.Token);
                Field("isUpdateAdmin").SetValue(reopened, true);
                var restored = (RememberedListView)Field("peers").GetValue(reopened)!;
                ((Forms.Button)Field("pairButton").GetValue(reopened)!).Click += (_, _) => clicks++;
                ((PageSwitcher)Field("rolePages").GetValue(reopened)!).SelectedIndex = 1;
                Require(restored.Focused && restored.SelectedItems.Count == 1 && restored.FocusedItem?.Tag as Peer == moved &&
                    restored.ClientRectangle.IntersectsWith(restored.FocusedItem.Bounds) && clicks == 2, "ui.device_restart_renamed");
                SendMessage(restored.Handle, 0x100, (IntPtr)Forms.Keys.Enter, (IntPtr)1);
                Require(clicks == 3 && Field("selectedPeer").GetValue(reopened) as Peer == moved, "ui.device_restart_enter");
                reopened.Close();
                form.Activate();
                // End a simulated session with the keyboard on a different row.
                typeof(MainForm).GetProperty("supportSession", flags)!.SetValue(form, true);
                Set("client", new RemoteClient(new Connection(moved.Host, moved.Port, moved.Fingerprint, "fixture"),
                    (_, _) => throw new IOException("No network in the keyboard fixture.")));
                devices[moved.Fingerprint] = new(moved, Online: true);
                Call("RenderPeers");
                list.Items[0].Selected = true;
                Get<Forms.Control>("discoverButton").Focus();
                var end = typeof(MainForm).GetMethod("TerminateControllerSessionAsync", flags)!;
                await (Task<bool>)end.Invoke(form, [true])!;
                Require(list.Focused && list.FocusedItem?.Tag as Peer == moved && clicks == 3, "ui.device_focus_after_end");
                Require(Key(Forms.Keys.Enter) == list.Items.Count - 1 && clicks == 4, "ui.device_reconnect_after_end");
                await FinishAsync(); return;
            }
            var peer = new Peer("PC-YOLANDE", "127.0.0.2", 45832, new string('c', 64));
            Set("selectedPeer", peer);
            var deviceType = typeof(MainForm).GetNestedType("FleetDevice", BindingFlags.NonPublic)!;
            var device = Activator.CreateInstance(deviceType, peer, "0.5.3.0", "", true, "finalizing", 0, "")!;
            Call("RecordDevice", device, new AgentUpdateProgress("finalizing", 0, 0));
            var peers = Get<RememberedListView>("peers");
            if (scope == "header")
            {
                AppTheme.SetPreference("dark"); Call("SelectControllerPage", 0);
                foreach (int width in new[] { 1663, 1060 })
                {
                    form.Size = new(width, 860); await Task.Delay(150, stop.Token); Capture("connection-header-" + width); HeaderFits("connection-" + width);
                    foreach (var button in new[] { Get<Forms.Control>("discoverButton"), Get<Forms.Control>("updateAllDevices") })
                    {
                        var bounds = button.RectangleToScreen(button.ClientRectangle); bool visible = button.Visible;
                        for (var parent = button.Parent; parent != null; parent = parent.Parent)
                            visible &= parent.RectangleToScreen(parent.ClientRectangle).Contains(bounds);
                        Require(visible, "ui.button_unclipped_" + button.Name + "_" + width, new { bounds });
                    }
                }
            }
            foreach (int width in redlineOnly ? Array.Empty<int>() : new[] { 1280, 1060 })
            {
                form.Size = new(width, 860); peers.Items[0].Selected = true; peers.Focus();
                await Task.Delay(150, stop.Token);
                int columns = peers.Columns.Cast<Forms.ColumnHeader>().Sum(column => column.Width);
                Require(columns <= peers.ClientSize.Width && (UiWindowStyle(peers.Handle, -16) & 0x100000) == 0, "ui.columns_fit_" + width, new { columns, viewport = peers.ClientSize.Width });
                Capture("fleet-" + width);
                using var row = new Bitmap(peers.Width, peers.Height);
                peers.DrawToBitmap(row, peers.ClientRectangle);
                Require(row.GetPixel(peers.Columns[0].Width - 5, peers.Items[0].Bounds.Top + 8).ToArgb() == Color.FromArgb(227, 246, 248).ToArgb(), "ui.teal_selection_" + width);
            }
            Set("supportSession", true); Set("heartbeatHealthy", true); Set("liveFrameFresh", true);
            Call("SelectControllerPage", 1);
            var charts = Get<ResourceMiniCharts>("headerCharts");
            var frameSize = scope == "fullscreen-autohide" ? Forms.Screen.FromControl(form).Bounds.Size : new Size(900, 700);
            using var frame = new Bitmap(frameSize.Width, frameSize.Height);
            using (var graphics = Graphics.FromImage(frame))
            using (var font = new Font("Segoe UI", 22))
            {
                graphics.Clear(Color.FromArgb(244, 247, 250));
                graphics.DrawString("Isolated UI test\nRemote screen area", font, Brushes.SlateGray, 48, 48);
            }
            Get<RemoteScreenView>("screen").Image = frame;
            if (scope == "fullscreen-autohide")
            {
                string stage = "initializing fullscreen check";
                using var fixtureDeadline = new CancellationTokenSource();
                _ = Task.Run(async () =>
                {
                    try
                    {
                        await Task.Delay(TimeSpan.FromSeconds(40), fixtureDeadline.Token);
                        File.WriteAllText(Path.Combine(output, "lab-result.json"), Json.Text(new { passed = false, fatal = "Fullscreen check stalled at: " + Volatile.Read(ref stage) }));
                    }
                    catch (OperationCanceledException) { }
                });
                Set("nextRoleCheck", long.MaxValue); Get<Forms.Timer>("renderTimer").Start();
                Get<Forms.Control>("streamOverlay").Visible = false;
                var viewer = Get<RemoteScreenView>("screen"); var surface = Get<Forms.Control>("screenSurface");
                var originalBounds = form.Bounds; var originalState = form.WindowState; var originalCursor = Forms.Cursor.Position;
                async Task FocusViewerAsync()
                {
                    Forms.Cursor.Position = viewer.PointToScreen(new Point(viewer.Width / 2, viewer.Height / 2));
                    mouse_event(2, 0, 0, 0, UIntPtr.Zero); mouse_event(4, 0, 0, 0, UIntPtr.Zero);
                    await Task.Delay(150, stop.Token);
                    if (Forms.Form.ActiveForm != form) throw new IOException("The guest viewer did not receive foreground focus after clicking it.");
                }
                void Restored(string route) => Require(Field("fullScreenHost").GetValue(form) == null &&
                    Get<Forms.Control>("shell").Visible && form.WindowState == originalState && form.Bounds == originalBounds && viewer.ContainsFocus,
                    "ui.fullscreen_autohide_restores_" + route, new { originalBounds, originalState, form.Bounds, form.WindowState,
                        viewer.ContainsFocus, fullScreen = Field("fullScreenHost").GetValue(form) != null, activeForm = Forms.Form.ActiveForm?.Name });
                try
                {
                    Forms.Cursor.Position = Forms.Screen.FromControl(form).Bounds.Location + new Size(400, 300);
                    await FocusViewerAsync();
                    stage = "entering fullscreen"; Call("SetFullScreen", true);
                    stage = "waiting for initial toolbar"; await Task.Delay(300, stop.Token);
                    var host = Get<Forms.Panel>("fullScreenHost"); var bar = Get<Forms.Control>("fullScreenToolbar");
                    async Task ObserveSlideAsync(bool shown, string direction)
                    {
                        var positions = new List<int>();
                        bool captured = false, surfaceStable = true;
                        var deadline = Stopwatch.StartNew();
                        while (deadline.ElapsedMilliseconds < 2000)
                        {
                            positions.Add(bar.Top);
                            surfaceStable &= surface.Bounds == host.ClientRectangle;
                            if (bar.Visible && bar.Top < 0 && bar.Top > -bar.Height && !captured)
                            { Capture("fullscreen-slide-" + direction); captured = true; }
                            if (shown ? bar.Visible && bar.Top == 0 : !bar.Visible && bar.Top <= -bar.Height) break;
                            await Task.Delay(16, stop.Token);
                        }
                        Require(captured && surfaceStable && positions.Distinct().Count() > 2 &&
                            (shown ? bar.Visible && bar.Top == 0 : !bar.Visible && bar.Top <= -bar.Height),
                            "ui.fullscreen_slide_" + direction, new { positions, surfaceStable, bar.Bounds, bar.Visible });
                    }
                    Require(bar.Visible && bar.Top == 0 && bar.Width == host.ClientSize.Width && bar.Height >= 34 &&
                        surface.Bounds == host.ClientRectangle, "ui.fullscreen_autohide_initial_overlay", new { bar.Bounds, surface = surface.Bounds, host.ClientRectangle });
                    var endSupport = Get<Forms.Button>("fullScreenEndSupport"); var exit = Get<Forms.Button>("exitFullScreen");
                    Require(endSupport.Visible && endSupport.Enabled && endSupport.Text == UiText.EndSupport &&
                        endSupport.Parent == bar && exit.Right <= endSupport.Left && bar.ClientRectangle.Contains(endSupport.Bounds),
                        "ui.fullscreen_end_support_next_to_exit", new { exit = exit.Bounds, endSupport = endSupport.Bounds, endSupport.Text });
                    var away = host.PointToScreen(new Point(host.Width / 2, host.Height / 2));
                    stage = "observing slide out";
                    Forms.Cursor.Position = away; await ObserveSlideAsync(false, "out");
                    Require(!bar.Visible && surface.Bounds == host.ClientRectangle, "ui.fullscreen_autohide_fills_display", new { surface.Bounds, host.ClientRectangle });
                    await FocusViewerAsync();
                    Capture("fullscreen-autohide-hidden");
                    stage = "observing slide in";
                    Forms.Cursor.Position = host.PointToScreen(new Point(10, 0)); await ObserveSlideAsync(true, "in");
                    Require(bar.Visible && surface.Bounds == host.ClientRectangle, "ui.fullscreen_autohide_top_edge_overlay");
                    Capture("fullscreen-autohide-revealed");
                    Forms.Cursor.Position = bar.PointToScreen(new Point(bar.Width / 2, bar.Height / 2));
                    await Task.Delay(1400, stop.Token);
                    Require(bar.Visible, "ui.fullscreen_autohide_hover_keeps_open");
                    Forms.Cursor.Position = away; await Task.Delay(600, stop.Token);
                    Require(bar.Visible, "ui.fullscreen_autohide_leave_grace");
                    await Task.Delay(900, stop.Token);
                    Require(!bar.Visible && surface.Bounds == host.ClientRectangle, "ui.fullscreen_autohide_leave_hides");
                    stage = "restoring the window";
                    await FocusViewerAsync();
                    await ViewerChordAsync([0xA2, 0xA4, 0x7B]); Restored("shortcut");
                    Call("SetFullScreen", true); await Task.Delay(1400, stop.Token);
                    host = Get<Forms.Panel>("fullScreenHost");
                    Forms.Cursor.Position = host.PointToScreen(new Point(10, 0)); await Task.Delay(350, stop.Token);
                    Get<Forms.Button>("exitFullScreen").PerformClick(); Restored("button");
                    stage = "creating offline client";
                    Set("client", new RemoteClient(new Connection("127.0.0.2", 45832, peer.Fingerprint, new string('e', 64)),
                        async (_, ct) => { await Task.Delay(20, ct); throw new InvalidOperationException("This UI fixture has no remote agent."); }));
                    Call("SetFullScreen", true); await Task.Delay(350, stop.Token);
                    Forms.Cursor.Position = endSupport.PointToScreen(new Point(endSupport.Width / 2, endSupport.Height / 2));
                    stage = "ending support";
                    Capture("fullscreen-end-support"); endSupport.PerformClick();
                    var ending = Stopwatch.StartNew();
                    while (Get<bool>("terminating") && ending.ElapsedMilliseconds < 5000) await Task.Delay(50, stop.Token);
                    Require(!Get<bool>("supportSession") && !Get<bool>("terminating") && Field("client").GetValue(form) == null &&
                        Field("fullScreenHost").GetValue(form) == null && Get<Forms.Control>("shell").Visible &&
                        form.Bounds == originalBounds,
                        "ui.fullscreen_end_support_ends_session", new { form.Bounds, form.WindowState });
                }
                finally { fixtureDeadline.Cancel(); Forms.Cursor.Position = originalCursor; viewer.Image = null; }
                await FinishAsync(); return;
            }
            if (scope == "toolbar")
            {
                Get<RouteStatusLabel>("streamStatus").Text = "Direct LAN · H.264 · 0.9 fps · 0.1 Mbit/s · capture 341 ms";
                var actionToolbar = form.Controls.Find("viewerToolbar", true).Single();
                var actions = new[] { Get<Forms.Button>("secureAttention"), Get<Forms.Button>("fullScreenButton") };
                var visibleToolbarControls = new[] { Get<Forms.Control>("monitor"), Get<Forms.Control>("mouseEnabled"), Get<Forms.Control>("shareClipboard"),
                    Get<Forms.Control>("relayEconomy"), actions[0], actions[1] };
                foreach (int width in new[] { 1678, 1060 })
                {
                    form.Size = new(width, 940); await Task.Delay(150, stop.Token);
                    Require(visibleToolbarControls.All(control => control.Visible && actionToolbar.RectangleToScreen(actionToolbar.ClientRectangle)
                        .Contains(control.RectangleToScreen(control.ClientRectangle))) && Bounds("secureAttention").Right <= Bounds("fullScreenButton").Left,
                        "ui.viewer_toolbar_fits_" + width, new { actionToolbar.Bounds, controls = visibleToolbarControls.Select(control => new { control.Name, control.Bounds }) });
                    Require(form.Controls.Find("adminMode", true).Single().Visible && Get<Forms.Control>("navScreen").Visible &&
                        Get<Forms.Control>("streamStatus").Visible && Get<Forms.Control>("inputStatus").Visible &&
                        Bounds("streamStatus").Top >= Bounds("screenSurface").Bottom &&
                        new[] { "remoteText", "typeText", "enterKey", "pauseViewing" }.All(id => form.Controls.Find(id, true).Length == 0),
                        "ui.viewer_sidebar_footer_retained_" + width);
                    Capture(width == 1678 ? "viewer-toolbar-wide" : "viewer-toolbar-minimum");
                }
                actions[1].PerformClick(); await Task.Delay(150, stop.Token); Capture("viewer-toolbar-fullscreen");
                Require(Field("fullScreenHost").GetValue(form) != null, "ui.viewer_toolbar_enters_fullscreen");
                Get<Forms.Button>("exitFullScreen").PerformClick(); await Task.Delay(150, stop.Token);
                Require(Field("fullScreenHost").GetValue(form) == null && Get<RemoteScreenView>("screen").ContainsFocus &&
                    actions.All(action => action.Visible && action.Parent == actionToolbar), "ui.viewer_toolbar_restores_focus");
                Get<RemoteScreenView>("screen").Image = null; await FinishAsync(); return;
            }
            if (scope is "fullscreen" or "fullscreen-tray")
            {
                AppTheme.SetPreference("dark");
                Set("nextRoleCheck", long.MaxValue);
                Get<Forms.Timer>("renderTimer").Start();
                var viewer = Get<RemoteScreenView>("screen");
                var surface = Get<Forms.Control>("screenSurface");
                bool attached = true;
                surface.ParentChanged += (_, _) =>
                {
                    if (surface.Parent is { } parent) attached &= parent.IsHandleCreated && parent.FindForm() == form;
                };
                int paints = 0;
                viewer.Paint += (_, _) => paints++;
                Get<Forms.Control>("streamOverlay").Visible = false;
                foreach (var state in new[] { Forms.FormWindowState.Normal, Forms.FormWindowState.Maximized })
                {
                    form.WindowState = state;
                    for (int i = 0; i < 3; i++)
                    {
                        if (i == 2)
                        {
                            Call("HideToTray"); Call("RestoreFromTray");
                            Require(form.IsHandleCreated && form.Created && form.WindowState == state, $"ui.fullscreen_tray_{state}");
                        }
                        int before = paints;
                        if (i > 0) Get<Forms.Button>("fullScreenButton").PerformClick();
                        else Call("SetFullScreen", true);
                        Require(attached, $"ui.fullscreen_attached_{state}_{i}", new { form.Created, form.IsHandleCreated, hostHandleCreated = Get<Forms.Panel>("fullScreenHost").IsHandleCreated });
                        Require(Field("fullScreenHost").GetValue(form) != null, $"ui.fullscreen_entered_{state}_{i}");
                        Require(paints > before, $"ui.fullscreen_repaint_{state}_{i}");
                        await Task.Delay(150, stop.Token);
                        var area = viewer.RectangleToScreen(viewer.ClientRectangle);
                        Require(viewer.Visible && area.Width > 0 && area.Height > 0 && viewer.Image == frame,
                            $"ui.fullscreen_surface_{state}_{i}", new { viewer.Visible, area, form.Opacity });
                        var host = Get<Forms.Panel>("fullScreenHost");
                        var exit = Get<Forms.Button>("exitFullScreen");
                        Require(host.Visible && host.Bounds == form.ClientRectangle && exit.Visible &&
                            host.RectangleToScreen(host.ClientRectangle).Contains(exit.RectangleToScreen(exit.ClientRectangle)),
                            $"ui.fullscreen_toolbar_{state}_{i}");
                        using var pixels = new Bitmap(area.Width, area.Height);
                        using (var graphics = Graphics.FromImage(pixels)) graphics.CopyFromScreen(area.Location, Point.Empty, area.Size);
                        pixels.Save(Path.Combine(output, $"fullscreen-{state}-{i}.png"));
                        Require(pixels.GetPixel(pixels.Width / 2, pixels.Height / 2).ToArgb() == frame.GetPixel(frame.Width / 2, frame.Height / 2).ToArgb(),
                            $"ui.fullscreen_pixels_{state}_{i}");
                        before = paints;
                        if (i > 0) exit.PerformClick();
                        else Call("SetFullScreen", false);
                        Require(paints > before, $"ui.fullscreen_exit_repaint_{state}_{i}");
                        Require(Field("fullScreenHost").GetValue(form) == null, $"ui.fullscreen_exited_{state}_{i}");
                        await Task.Delay(150, stop.Token);
                        Require(viewer.Visible && viewer.Image == frame && form.WindowState == state,
                            $"ui.fullscreen_restores_{state}_{i}");
                    }
                }
                viewer.Image = null;
                await FinishAsync(); return;
            }
            int Pixels(int value) => (int)Math.Round(value * form.DeviceDpi / 96f);
            form.ClientSize = new(Pixels(216 + 1447), Pixels(900)); await Task.Delay(150, stop.Token);
            if (scope == "header")
            {
                var title = Get<Forms.Control>("headerTitle"); var originalFont = title.Font;
                using var largerFont = new Font(originalFont.FontFamily, originalFont.Size * 1.25f, originalFont.Style);
                title.Font = largerFont; HeaderFits("viewer-larger-title"); title.Font = originalFont;
                HeaderFits("viewer-wide");
            }
            double[] cpu = [32, 42, 47, 38, 38, 37, 10, 10, 8, 4, 8, 15, 11, 7, 7, 7, 4, 6, 6, 5, 6, 4, 5, 4, 6];
            for (int i = 0; i < 36; i++)
                charts.Add(cpu[(int)Math.Round(i * (cpu.Length - 1) / 35d)], i < 3 ? 68 + i * 7 : i < 11 ? 88 : i < 22 ? 78 : 82,
                    i is >= 10 and <= 14 ? 20 - Math.Abs(i - 12) * 8 : 0, i is >= 10 and <= 14 ? 20 - Math.Abs(i - 12) * 8 : 1);
            var chartBounds = Bounds("headerCharts");
            Require(chartBounds.Left >= Bounds("headerTitle").Right && chartBounds.Right <= Bounds("statusPill").Left && charts.Width > 440 && charts.Height > 40,
                "ui.charts_use_header_gap", new { chartBounds, title = Bounds("headerTitle"), status = Bounds("statusPill") });
            var toolbarControls = new Forms.Control[]
            {
                form.Controls.Find("monitorLabel", true).Single(), Get<Forms.Control>("monitor"), Get<Forms.Control>("mouseEnabled"),
                Get<Forms.Control>("shareClipboard"), Get<Forms.Control>("relayEconomy")
            };
            double[] centers = toolbarControls.Select(control => control.RectangleToScreen(control.ClientRectangle))
                .Select(bounds => bounds.Top + bounds.Height / 2d).ToArray();
            Require(centers.Max() - centers.Min() <= 2, "ui.viewer_toolbar_centered", new { centers });
            Capture("viewer-wide");
            var shell = Get<Forms.TableLayoutPanel>("shell");
            var headerPanel = Get<Forms.Panel>("header");
            var toolbar = form.Controls.Find("viewerToolbar", true).Single();
            using (var image = new Bitmap(headerPanel.Width, headerPanel.Height + toolbar.Height))
            {
                headerPanel.DrawToBitmap(image, new Rectangle(0, 0, headerPanel.Width, headerPanel.Height));
                toolbar.DrawToBitmap(image, new Rectangle(0, headerPanel.Height, toolbar.Width, toolbar.Height));
                image.Save(Path.Combine(output, "viewer-header-reference.png"));
            }
            Require(headerPanel.Height == Pixels(116) && toolbar.Height == Pixels(52), "ui.viewer_header_reference_size",
                new { height = Bounds("header").Height, dpi = form.DeviceDpi, shellRow = shell.RowStyles[0].Height, shellRowType = shell.RowStyles[0].SizeType,
                    shellRows = shell.GetRowHeights(), toolbar = toolbar.Bounds,
                    titlePreferred = Get<Forms.Control>("headerTitle").PreferredSize,
                    chartsPreferred = charts.PreferredSize, headerPreferred = headerPanel.PreferredSize });
            form.Size = new(1060, 720); await Task.Delay(150, stop.Token);
            charts.Add(6, 82, 0, 1);
            if (scope == "header") HeaderFits("viewer-minimum");
            Require(Bounds("headerCharts").Top >= Bounds("headerSubtitle").Bottom && Bounds("headerCharts").Right <= Bounds("header").Right && charts.Height >= 64,
                "ui.charts_fit_minimum", new { charts = Bounds("headerCharts"), subtitle = Bounds("headerSubtitle") });
            Capture("viewer-minimum");
            form.ClientSize = new(Pixels(216 + 1447), Pixels(900)); await Task.Delay(150, stop.Token);
            Require(headerPanel.Height == Pixels(116), "ui.viewer_header_height_restored_after_resize", new { headerPanel.Height });
            if (scope == "header") { Get<RemoteScreenView>("screen").Image = null; await FinishAsync(); return; }
            var controlToggle = Get<Forms.CheckBox>("mouseEnabled");
            controlToggle.AccessibilityObject.DoDefaultAction(); await Task.Delay(50, stop.Token);
            Require(!controlToggle.Checked, "ui.viewer_checkbox_accessible_toggle");
            controlToggle.AccessibilityObject.DoDefaultAction();
            for (int i = 0; i < 12; i++)
                foreach (var control in toolbarControls) control.Refresh();
            Capture("viewer-after-repaints");
            var selector = Get<Forms.ComboBox>("monitor");
            selector.AccessibilityObject.DoDefaultAction(); await Task.Delay(50, stop.Token);
            Require(selector.DroppedDown, "ui.viewer_selector_accessible_open");
            selector.DroppedDown = false;
            static IEnumerable<Forms.Control> Descendants(Forms.Control parent) => parent.Controls.Cast<Forms.Control>()
                .SelectMany(control => new[] { control }.Concat(Descendants(control)));
            var controls = Descendants(form).ToArray();
            Require(typeof(MainForm).GetField("viewerTips", flags) == null &&
                controls.OfType<Forms.Label>().All(label => !label.AutoEllipsis) &&
                controls.OfType<Forms.ListView>().All(list => !list.ShowItemToolTips &&
                    list.Items.Cast<Forms.ListViewItem>().All(item => item.ToolTipText.Length == 0)) &&
                Get<Forms.NotifyIcon>("tray").Text.Length == 0, "ui.no_hover_tooltips");
            if (!redlineOnly)
            {
                foreach (byte[] chord in new byte[][] { [0xA2, 0xA4, 0x7B], [0xA3, 0xA1, 0x7B, 0x7B] })
                {
                    form.Activate(); Get<Forms.Control>("screen").Focus();
                    await ViewerChordAsync(chord);
                    Require(Field("fullScreenHost").GetValue(form) != null, "ui.shortcut_enters_fullscreen_" + chord[1]);
                    await ViewerChordAsync(chord);
                    Require(Field("fullScreenHost").GetValue(form) == null, "ui.shortcut_exits_fullscreen_" + chord[1]);
                }
            }
            Get<RemoteScreenView>("screen").Image = null;
        }
        finally { form.Close(); }
        loopbackController = LaunchLoopbackProduct(false, Path.Combine(output, "notice-scale-data"));
        product = loopbackController;
        await WaitUiAsync();
        await TrySetGuestScaleAsync(125);
        using var notice = (Forms.Form)Activator.CreateInstance(typeof(MainForm).Assembly.GetType("RemoteDebugger.SupportConnectionNotice")!)!;
        Require(notice.Controls.OfType<Forms.Label>().All(label => !label.AutoEllipsis), "ui.notice_has_no_hover_tooltips");
        var progress = (Forms.Panel)notice.GetType().GetField("progress", flags)!.GetValue(notice)!;
        var elapsed = new Stopwatch();
        double? closedAt = null;
        notice.Shown += (_, _) => elapsed.Start();
        notice.FormClosed += (_, _) => closedAt = elapsed.Elapsed.TotalSeconds;
        var cursor = Forms.Cursor.Position;
        try
        {
            notice.Show();
            await Task.Delay(150, stop.Token);
            using (var bitmap = new Bitmap(notice.Width, notice.Height))
            {
                notice.DrawToBitmap(bitmap, notice.ClientRectangle);
                bitmap.Save(Path.Combine(output, "notice-at-display-scale.png"));
            }
            using (var graphics = notice.CreateGraphics())
            {
                var labels = notice.Controls.OfType<Forms.Label>().Select(label => new
                {
                    label.Text, label.Size,
                    measured = Forms.TextRenderer.MeasureText(graphics, label.Text, label.Font, new Size(label.Width, int.MaxValue),
                        Forms.TextFormatFlags.WordBreak | Forms.TextFormatFlags.NoPrefix)
                }).ToArray();
                Require(labels.All(label => label.measured.Height <= label.Size.Height && label.measured.Width <= label.Size.Width),
                    "ui.notice_text_fits_at_display_scale", new { notice.DeviceDpi, notice.ClientSize, labels });
            }
            Forms.Cursor.Position = notice.PointToScreen(new Point(notice.Width / 2, notice.Height / 2));
            int fullWidth = notice.ClientSize.Width - progress.Left, previousWidth = fullWidth;
            Thread.Sleep(1200); // A delayed UI tick must not extend the notice's lifetime.
            while (closedAt == null && elapsed.Elapsed.TotalSeconds < 12)
            {
                await Task.Delay(100, stop.Token);
                if (closedAt != null) break;
                double expected = Math.Max(0, 1 - elapsed.Elapsed.TotalSeconds / 10);
                if (progress.Width > previousWidth || Math.Abs(progress.Width / (double)fullWidth - expected) > .035)
                    throw new IOException("Notice countdown diverged from elapsed time.");
                previousWidth = progress.Width;
                if (elapsed.Elapsed.TotalSeconds is > 4.8 and < 5.05)
                {
                    using var bitmap = new Bitmap(notice.Width, notice.Height);
                    notice.DrawToBitmap(bitmap, notice.ClientRectangle);
                    bitmap.Save(Path.Combine(output, "notice-halfway.png"));
                }
            }
            Require(closedAt is >= 9.9 and < 10.5, "ui.notice_closes_after_ten_seconds_while_hovered",
                new { closedAt, fullWidth, notice.DeviceDpi });
        }
        finally { Forms.Cursor.Position = cursor; notice.Close(); await CleanupLoopbackProcessesAsync(); }
        await FinishAsync();
    }

    [DllImport("user32.dll", EntryPoint = "GetWindowLongW")] private static extern int UiWindowStyle(IntPtr window, int index);
}
