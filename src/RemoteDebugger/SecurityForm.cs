using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal sealed class SecurityForm : Forms.Form
{
    private readonly SecurityMigrationStore store;
    private readonly Forms.TextBox passphrase = new() { Name = "securityPassphrase", UseSystemPasswordChar = true, MaxLength = 1024, Dock = Forms.DockStyle.Top };
    private readonly Forms.Button create = new() { Name = "securityCreate", AutoSize = true, MinimumSize = new(180, 38), Cursor = Forms.Cursors.Hand };
    private readonly Forms.Label status = new() { Name = "securityStatus", AutoSize = true, MaximumSize = new(650, 0) };
    private readonly Forms.TableLayoutPanel inputs = new() { AutoSize = true, Dock = Forms.DockStyle.Top, ColumnCount = 1 };
    private readonly CancellationTokenSource lifetime = new();
    private bool busy;
    public bool SettingsChanged { get; private set; }

    public SecurityForm(string root)
    {
        store = new(root);
        Name = "securityWindow"; Text = UiText.SecurityTitle; Font = new Font("Segoe UI", 10.5F);
        BackColor = Color.FromArgb(247, 249, 250); ForeColor = Color.FromArgb(24, 48, 57);
        StartPosition = Forms.FormStartPosition.CenterParent; Width = 780; Height = 650; MinimumSize = new(660, 560);
        AutoScaleMode = Forms.AutoScaleMode.Dpi; MinimizeBox = false; MaximizeBox = false;
        var layout = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Fill, Padding = new(28), ColumnCount = 1, RowCount = 6 };
        for (int i = 0; i < 6; i++) layout.RowStyles.Add(new(i == 4 ? Forms.SizeType.Percent : Forms.SizeType.AutoSize, i == 4 ? 100 : 0));
        layout.ColumnStyles.Add(new(Forms.SizeType.Percent, 100));
        layout.Controls.Add(new Forms.Label { Text = UiText.SecurityTitle, AutoSize = true, Font = new Font(Font.FontFamily, 21, FontStyle.Bold), Margin = new(0, 0, 0, 12) }, 0, 0);
        bool unlock = store.CanUnlock;
        var intro = new Forms.Label { Text = unlock ? UiText.SecurityUnlockHelp : InternetSettings.Load(root)?.IsProtected == true ? UiText.SecurityProtected : UiText.InternetSetupRequired, AutoSize = true, MaximumSize = new(660, 0), Margin = new(0, 0, 0, 20) };
        layout.Controls.Add(intro, 0, 1);
        inputs.Controls.Add(new Forms.Label { Text = UiText.SecurityPassphrase, AutoSize = true }); inputs.Controls.Add(passphrase);
        inputs.Visible = create.Visible = unlock;
        inputs.Margin = new(0, 0, 0, 16); layout.Controls.Add(inputs, 0, 2);
        create.Text = UiText.SecurityUnlock;
        create.BackColor = Color.FromArgb(8, 127, 131); create.ForeColor = Color.White; create.FlatStyle = Forms.FlatStyle.Flat;
        create.FlatAppearance.BorderSize = 0;
        var actions = new Forms.FlowLayoutPanel { AutoSize = true, Dock = Forms.DockStyle.Top, Margin = new(0, 0, 0, 14) };
        actions.Controls.Add(create); layout.Controls.Add(actions, 0, 3);
        status.Margin = new(0, 16, 0, 0); layout.Controls.Add(status, 0, 5);
        Controls.Add(layout);
        create.Click += async (_, _) => await UnlockAsync();
        FormClosing += (_, e) => { if (busy) { lifetime.Cancel(); e.Cancel = true; status.Text = UiText.SecurityStopping; } };
        FormClosed += (_, _) => lifetime.Cancel();
        AppTheme.Apply(this);
    }

    private async Task UnlockAsync()
    {
        busy = true; create.Enabled = false; status.Text = UiText.SecurityWorking;
        string password = passphrase.Text; passphrase.Clear();
        try
        {
            await Task.Run(() => store.Unlock(password), lifetime.Token);
            SettingsChanged = true;
            busy = false; DialogResult = Forms.DialogResult.OK; Close();
        }
        catch (Exception ex)
        {
            create.Enabled = true;
            status.Text = ex is System.Security.Cryptography.CryptographicException ? UiText.SecurityWrongPassphrase : UiText.SecuritySetupFailed;
        }
        finally { password = ""; busy = false; }
    }
}
