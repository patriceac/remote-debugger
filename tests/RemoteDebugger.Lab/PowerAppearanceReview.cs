using System.Drawing;
using System.Globalization;
using System.IO;
using System.IO.Pipes;
using System.Reflection;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger.Lab;

internal sealed partial class LabForm
{
    private async Task PowerAppearanceAsync()
    {
        WindowState = Forms.FormWindowState.Minimized;
        void Require(bool condition, string id, object? evidence = null)
        {
            if (!condition) throw new IOException(id + ": " + Json.Text(evidence));
            Pass("powerappearance." + id, id, evidence);
        }
        void Fits(Forms.Control parent)
        {
            foreach (Forms.Control child in parent.Controls)
            {
                if (!child.Visible) continue;
                Require(parent.ClientRectangle.Contains(child.Bounds), parent.Name + "." + child.Name + ".fits");
                Fits(child);
            }
        }
        async Task Capture(Forms.Form form, string name)
        {
            form.Activate(); form.Refresh(); await Task.Delay(150, stop.Token);
            using var image = new Bitmap(form.Width, form.Height);
            if (scope is "restart" or "restart-options") form.DrawToBitmap(image, new Rectangle(Point.Empty, image.Size));
            else
            {
                using var graphics = Graphics.FromImage(image);
                graphics.CopyFromScreen(form.Location, Point.Empty, image.Size);
            }
            image.Save(Path.Combine(output, name + ".png"));
        }
        if (scope == "restart-menu")
        {
            UiCulture.Apply(CultureInfo.GetCultureInfo("en"));
            const BindingFlags fields = BindingFlags.Instance | BindingFlags.NonPublic;
            string root = Path.Combine(output, "restart-menu");
            Vault.Save(Path.Combine(root, "internet.dpapi"), System.Text.Json.JsonSerializer.SerializeToUtf8Bytes(
                new InternetSettings("https://ui.invalid", SecurityId: Guid.NewGuid().ToString("N"), GroupId: new string('A', 64)), Json.Options));
            using var form = new MainForm(startAgent: false, dataRoot: root, loopbackOnly: true, languageOverride: "en");
            FieldInfo Field(string name) => typeof(MainForm).GetField(name, fields)!;
            Field("quitting").SetValue(form, true);
            form.Show();
            ((Forms.Timer)Field("renderTimer").GetValue(form)!).Stop();
            ((Forms.Timer)Field("resourceRefreshTimer").GetValue(form)!).Stop();
            Field("supportSession").SetValue(form, true);
            Field("heartbeatHealthy").SetValue(form, true);
            var navigation = form.Controls.Find("workspaceNavigation", true).Single();
            foreach (bool canRestoreSignIn in new[] { true, false })
            {
                ((PageSwitcher)Field("rolePages").GetValue(form)!).SelectedIndex = 1;
                Field("internetConfigured").SetValue(form, canRestoreSignIn);
                typeof(MainForm).GetMethod("RefreshPowerControls", fields)!.Invoke(form, null);
                var restart = navigation.Controls.OfType<WorkspaceButton>().Single(button => button.Visible && button.Glyph == UiGlyph.Restart);
                Require(restart.Enabled && restart.Text == "Restart remote PC" && restart.AccessibleName == restart.Text,
                    "single_restart_action_" + canRestoreSignIn);
                var connection = new Connection("127.0.0.2", 45832, new string('a', 64), new string('b', 64));
                string pipeName = "rd-restart-menu-" + Guid.NewGuid().ToString("N");
                await using var server = new NamedPipeServerStream(pipeName, PipeDirection.InOut, 1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous);
                Field("client").SetValue(form, new RemoteClient(connection, async (_, ct) =>
                {
                    var transport = new NamedPipeClientStream(".", pipeName, PipeDirection.InOut, PipeOptions.Asynchronous);
                    await transport.ConnectAsync(ct);
                    return transport;
                }));
                restart.PerformClick();
                await server.WaitForConnectionAsync(stop.Token);
                var request = await Wire.ReadAsync<Request>(server, stop.Token);
                Require(request.Operation == "power.preflight", "restart_preflight_" + canRestoreSignIn);
                var preflight = new PowerPreflight("PC-TEST", "test", true, "", AccountSid: "S-1-5-21-1000-1000-1000-1001",
                    BootId: "fixture-boot", SignInScreenAvailable: canRestoreSignIn);
                await Wire.WriteAsync(server, Reply.Success(request.Id, preflight), stop.Token);
                string dialogName = canRestoreSignIn ? "prepareWindowsSignIn" : "restartOptions";
                await WaitWorkflowAsync(() => Task.FromResult(Forms.Application.OpenForms[dialogName] is { Visible: true }), 5);
                var confirmation = Forms.Application.OpenForms[dialogName]!;
                ((Forms.Button)confirmation.CancelButton!).PerformClick();
                await WaitWorkflowAsync(() => Task.FromResult(Field("powerBusy").GetValue(form) is false), 5);
                Require(Field("supportSession").GetValue(form) is true, "restart_dialog_cancelled_" + canRestoreSignIn);
            }
            Field("client").SetValue(form, null);
            form.Close();
            await FinishAsync();
            Close();
            return;
        }
        if (scope == "restart-ended-session")
        {
            const BindingFlags privateInstance = BindingFlags.Instance | BindingFlags.NonPublic;
            using var form = new MainForm(startAgent: false, dataRoot: Path.Combine(output, "denied-session"), loopbackOnly: true, languageOverride: "en");
            FieldInfo Field(string name) => typeof(MainForm).GetField(name, privateInstance)!;
            Field("agentIdle").SetValue(form, true);
            form.Show();
            ((Forms.Timer)Field("renderTimer").GetValue(form)!).Stop();
            var connection = new Connection("127.0.0.2", 45832, new string('a', 64), new string('b', 64));
            foreach (string error in new[] { "access_denied", "session_ended" })
            {
                int transportCalls = 0;
                Field("client").SetValue(form, new RemoteClient(connection, (_, _) =>
                {
                    transportCalls++;
                    throw new RemoteOperationException(error, "The support grant was rejected.");
                }));
                var restart = (Task)typeof(MainForm).GetMethod("OpenAttendedRestartAsync", privateInstance)!.Invoke(form, ["PC-TEST"])!;
                await restart;
                Require(transportCalls == 1 && Field("client").GetValue(form) == null &&
                    Field("supportSession").GetValue(form) is false && Field("powerBusy").GetValue(form) is false &&
                    ((PageSwitcher)Field("controllerPages").GetValue(form)!).SelectedIndex == 0 &&
                    ((Forms.Label)Field("connectionState").GetValue(form)!).Text == UiText.SupportEndedNewCode, "restart_recovery_" + error);
            }
            Field("quitting").SetValue(form, true);
            form.Close();
            await FinishAsync();
            Close();
            return;
        }
        if (scope == "restart-options")
        {
            UiCulture.Apply(CultureInfo.GetCultureInfo("en"));
            AppTheme.SetPreference("dark");
            using var dialog = new RestartSignInForm("PC-DORIAN", true) { StartPosition = Forms.FormStartPosition.CenterScreen };
            dialog.Show(); Fits(dialog);
            var change = (Forms.Button)dialog.Controls.Find("changeSavedSignIn", true).Single();
            var field = (Forms.TextBox)dialog.Controls.Find("windowsSecret", true).Single();
            var pin = (Forms.RadioButton)dialog.Controls.Find("windowsPin", true).Single();
            var password = (Forms.RadioButton)dialog.Controls.Find("windowsPassword", true).Single();
            int collapsedHeight = dialog.Height;
            Require(!field.Visible && dialog.Replacement == null, "saved_sign_in_collapsed");
            await Capture(dialog, "restart-options-collapsed");
            change.PerformClick(); Fits(dialog);
            Require(field.Visible && field.Focused && pin.Checked && field.UseSystemPasswordChar && dialog.Replacement == null, "saved_pin_selected_and_blank");
            await Capture(dialog, "restart-options-expanded");
            password.Checked = true;
            Require(dialog.Replacement == null, "blank_keeps_saved_method");
            field.Text = "lab-only";
            Require(dialog.Replacement == ("lab-only", false), "replacement_from_visible_editor");
            change.PerformClick();
            Require(dialog.Height == collapsedHeight && !field.Visible && dialog.Replacement == null, "collapse_discards_draft");
            change.PerformClick();
            Require(field.TextLength == 0 && pin.Checked, "open_restores_saved_method");
            dialog.Close();
            foreach (string language in new[] { "fr", "es" })
            {
                UiCulture.Apply(CultureInfo.GetCultureInfo(language));
                using var translated = new RestartSignInForm("PC-DORIAN", false);
                translated.Show(); Fits(translated);
                ((Forms.Button)translated.Controls.Find("changeSavedSignIn", true).Single()).PerformClick();
                Fits(translated);
                translated.Close();
            }
            await FinishAsync();
            Close();
            return;
        }
        if (scope == "restart")
        {
            UiCulture.Apply(CultureInfo.GetCultureInfo("en"));
            bool cancelled = false;
            using var dialog = new PowerProgressForm(true, UiText.Get("AttendedWaiting"), () => cancelled = true)
                { StartPosition = Forms.FormStartPosition.CenterScreen };
            dialog.Show(); Fits(dialog);
            dialog.SetDeadline(DateTimeOffset.UtcNow.AddSeconds(9.4), countdown: true);
            dialog.SetStage(1, UiText.RestartCountdown);
            var clock = dialog.Controls.Find("powerCountdown", false).Single();
            await WaitWorkflowAsync(() => Task.FromResult(clock.Text == "00:05"), 10);
            await Capture(dialog, "restart-countdown");
            dialog.SetDeadline(DateTimeOffset.UtcNow.AddHours(1), countdown: false);
            dialog.SetStage(3, UiText.Get("RestartSignInManually"));
            Require(dialog.Controls.Find("restartNote", false).Single().Text == UiText.Get("RestartSignInManually"), "manual_sign_in_in_dialog");
            await Capture(dialog, "restart-manual-sign-in");
            ((Forms.Button)dialog.CancelButton!).PerformClick();
            Require(cancelled, "stop_waiting");
            dialog.CloseAfterOperation();
            await FinishAsync();
            return;
        }
        foreach (string language in new[] { "en", "fr", "es" })
        {
            UiCulture.Apply(CultureInfo.GetCultureInfo(language));
            foreach (string theme in new[] { "dark", "light" })
            {
                AppTheme.SetPreference(theme);
                foreach (bool restart in new[] { true, false })
                {
                    using var dialog = new PowerConfirmationForm(new PowerPreflight("PC-YOLANDE", @"PC-YOLANDE\yolan", true, ""), restart);
                    dialog.Show(); Fits(dialog);
                    Require(dialog.BackColor == (theme == "dark" ? AppTheme.Surface : Color.White), language + theme + restart + ".palette");
                    if (language == "en") await Capture(dialog, theme + (restart ? "-restart" : "-shutdown"));
                    if (restart)
                    {
                        var choice = (Forms.CheckBox)dialog.Controls.Find("oneTimeLogin", true).Single();
                        var password = (Forms.TextBox)dialog.Controls.Find("oneTimePassword", true).Single();
                        Require(!password.Visible && !dialog.OneTimeLogin, "sign_in_off_by_default");
                        choice.Checked = true; Fits(dialog);
                        Require(password.Visible && password.Enabled, "sign_in_expands");
                        if (language == "en") await Capture(dialog, theme + "-restart-expanded");
                    }
                    ((Forms.Button)dialog.CancelButton!).PerformClick();
                    Require(dialog.DialogResult == Forms.DialogResult.Cancel, "cancel");
                }
            }
        }
        UiCulture.Apply(CultureInfo.GetCultureInfo("en")); AppTheme.SetPreference("dark");
        using var table = new Forms.Form { Text = "Table header review", ClientSize = new(1050, 250), Font = new("Segoe UI", 10.5f) };
        var list = new RememberedListView { View = Forms.View.Details, Dock = Forms.DockStyle.Fill, BackColor = Color.White, BorderStyle = Forms.BorderStyle.None };
        list.Columns.Add("PID", 80); list.Columns.Add("Application", 240);
        list.Columns.Add("CPU % ▼", 100, Forms.HorizontalAlignment.Right); list.Columns.Add("RAM MiB", 110, Forms.HorizontalAlignment.Right);
        list.Columns.Add("Responding", 100); list.Columns.Add("Window", 240);
        list.Items.Add(new Forms.ListViewItem(["11236", "msedge", "0.0", "132.3", "—", "—"]));
        list.Items.Add(new Forms.ListViewItem(["11700", "RemoteDebugger", "2.1", "86.8", "Yes", "Remote Debugger"]));
        table.Controls.Add(list); AppTheme.Apply(table); table.Show();
        foreach (string state in new[] { "normal", "reordered", "wide", "theme-restored" })
        {
            if (state == "reordered") list.Columns[1].DisplayIndex = 5;
            if (state == "wide") list.Columns[1].Width = 1100;
            if (state == "theme-restored") { AppTheme.SetPreference("light"); AppTheme.SetPreference("dark"); list.Columns[1].Width = 240; }
            await Capture(table, "dark-table-" + state);
            // Sample the saved evidence inside the header, away from the native window edge.
            using var image = new Bitmap(Path.Combine(output, "dark-table-" + state + ".png"));
            var point = list.PointToScreen(new(list.ClientSize.Width - 32, 8)); point.Offset(-table.Left, -table.Top);
            Color actual = image.GetPixel(point.X, point.Y);
            Require(actual.ToArgb() == AppTheme.Input.ToArgb(), "header_fill_" + state,
                new { point.X, point.Y, actual = actual.ToArgb(), expected = AppTheme.Input.ToArgb() });
        }
        table.Close(); await FinishAsync();
    }
}
