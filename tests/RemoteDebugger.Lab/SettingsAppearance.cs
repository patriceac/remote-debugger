using System.Drawing;
using System.Globalization;
using System.IO;
using System.Reflection;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger.Lab;

internal sealed partial class LabForm
{
    private async Task SettingsAppearanceAsync()
    {
        WindowState = Forms.FormWindowState.Minimized;
        UiCulture.Apply(CultureInfo.GetCultureInfo("en"));
        string root = Path.Combine(output, "settings-fixture");
        ThemePreference.Save(root, "dark");
        Vault.Save(Path.Combine(root, "internet.dpapi"), System.Text.Json.JsonSerializer.SerializeToUtf8Bytes(
            new InternetSettings("https://ui.invalid", SecurityId: Guid.NewGuid().ToString("N"), GroupId: new string('A', 64)), Json.Options));
        using var form = new MainForm(startAgent: false, dataRoot: root, loopbackOnly: true, languageOverride: "en");
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        FieldInfo Field(string name) => typeof(MainForm).GetField(name, flags)!;
        Field("quitting").SetValue(form, true);
        form.Show();
        await Task.Yield();
        form.ClientSize = new(1307, 853);
        ((Forms.Timer)Field("renderTimer").GetValue(form)!).Stop();
        Field("privateSupportEnabled").SetValue(form, false);
        typeof(MainForm).GetMethod("RefreshUiState", flags)!.Invoke(form, null);
        var open = (Forms.Button)form.Controls.Find("openSettings", true).Single();
        var railLayout = (Forms.TableLayoutPanel)open.Parent!;
        var identity = railLayout.GetControlFromPosition(0, 4)!;
        var dialog = (SettingsDialog)Field("settingsDialog").GetValue(form)!;
        var theme = (Forms.ComboBox)dialog.Controls.Find("themeSelector", true).Single();
        var language = (Forms.ComboBox)dialog.Controls.Find("languageSelector", true).Single();

        void Require(bool condition, string id)
        {
            if (!condition) throw new IOException(id);
            Pass("settings." + id, id);
        }

        void Capture(Forms.Control surface, string name)
        {
            using var bitmap = new Bitmap(surface.ClientSize.Width, surface.ClientSize.Height);
            surface.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            bitmap.Save(Path.Combine(output, name + ".png"));
        }

        async Task Inspect(Action check)
        {
            await WaitWorkflowAsync(() => Task.FromResult(dialog.Visible), 5);
            try { check(); }
            finally { ((Forms.Button)dialog.CancelButton!).PerformClick(); }
        }

        Require(open.Visible && open.Text == "Settings" && open.Bottom <= identity.Top &&
            form.Controls.Find("themeSelector", true).Length == 0 && form.Controls.Find("languageSelector", true).Length == 0,
            "settings_above_pc_info");
        Capture((Forms.Control)Field("shell").GetValue(form)!, "settings-sidebar");
        var first = Inspect(() =>
        {
            Require(AppTheme.Dark && dialog.BackColor == AppTheme.Canvas && theme.Text == "Dark" && language.Text == "English",
                "opens_with_current_preferences");
            Capture(dialog, "settings-dark");
            theme.SelectedIndex = 1;
            Require(!AppTheme.Dark && dialog.BackColor != AppTheme.Canvas && ThemePreference.Load(root) == "light",
                "theme_applies_and_saves");
            language.SelectedIndex = 2;
            Require(LanguagePreference.Load(root) == "fr" && open.Text == "Paramètres" && dialog.Text == "Paramètres" &&
                dialog.Controls.Find("languageLabel", true).Single().Text == "Langue" && ((Forms.Button)dialog.CancelButton!).Text == "Fermer",
                "language_applies_and_saves");
            Capture(dialog, "settings-light");
        });
        open.PerformClick();
        await first;
        var again = Inspect(() => Require(theme.Text == UiText.Get("ThemeLight") && language.Text == "Français", "reopens_with_saved_preferences"));
        open.PerformClick();
        await again;

        var captionClose = dialog.Controls.Find("closeSettingsCaption", true).Single();
        var dismiss = (Forms.Button)dialog.CancelButton!;
        var displayDpis = new List<int>();
        foreach (var display in Forms.Screen.AllScreens)
        {
            form.Location = new(display.WorkingArea.Left + 32, display.WorkingArea.Top + 32);
            var layout = Inspect(() =>
            {
                displayDpis.Add(dialog.DeviceDpi);
                foreach (var control in new Forms.Control[] { theme, language, captionClose, dismiss })
                {
                    var bounds = dialog.RectangleToClient(control.RectangleToScreen(control.ClientRectangle));
                    if (!dialog.ClientRectangle.Contains(bounds))
                        throw new IOException($"Settings clipped {control.Name} at {dialog.DeviceDpi} DPI: {bounds} in {dialog.ClientRectangle}.");
                }
            });
            open.PerformClick();
            await layout;
        }
        Pass("settings.controls_fit_each_display", "controls_fit_each_display", new { displayDpis });
        form.Close();
        await FinishAsync();
        Close();
    }
}
