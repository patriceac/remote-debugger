using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal sealed class RestartSignInForm : Forms.Form
{
    private readonly Forms.RadioButton pin = new() { Name = "windowsPin", AutoSize = true };
    private readonly Forms.TextBox secret = new() { Name = "windowsSecret", UseSystemPasswordChar = true, MaxLength = 512, Dock = Forms.DockStyle.Fill };
    internal bool IsPin => pin.Checked;
    internal string Entered => secret.Text;
    internal RestartSignInForm(string machine, bool approve, bool? savedPin, bool correcting = false)
    {
        string T(string key) => UiText.Get("Attended" + key);
        Text = "Remote Debugger"; Name = approve ? "approveWindowsSignIn" : "prepareWindowsSignIn";
        StartPosition = Forms.FormStartPosition.CenterParent; FormBorderStyle = Forms.FormBorderStyle.FixedDialog;
        MaximizeBox = MinimizeBox = false; ShowInTaskbar = false; AutoScaleMode = Forms.AutoScaleMode.Dpi;
        Font = new("Segoe UI", 11); ClientSize = new(538, 351); BackColor = Color.White;
        var area = new Forms.FlowLayoutPanel { Dock = Forms.DockStyle.Fill, Padding = new(22), FlowDirection = Forms.FlowDirection.TopDown, WrapContents = false };
        Forms.Label Label(string text, bool bold = false)
        {
            var label = new Forms.Label { AutoSize = true, MaximumSize = new(485, 0), Text = text, UseMnemonic = false, Margin = new(0, 3, 0, 5) };
            if (bold) label.Font = new(Font, FontStyle.Bold);
            area.Controls.Add(label); return label;
        }
        var title = Label(UiText.Format(T(approve || correcting ? "UnlockTitle" : "RestartTitle"), machine), true);
        title.Font = new("Segoe UI", 19, FontStyle.Bold); title.ForeColor = Color.FromArgb(9, 42, 73); title.Margin = new(0, 0, 0, 14);
        var primary = new Forms.Button { Name = approve ? "validateSignIn" : "restartWithSignIn", AutoSize = true, MinimumSize = new(130, 42),
            Text = approve || correcting ? T("Approve") : UiText.Get("RestartPcAction"), BackColor = Color.Teal, ForeColor = Color.White, FlatStyle = Forms.FlatStyle.Flat };
        primary.FlatAppearance.BorderSize = 0;
        if (approve)
        {
            Label(T("ScreenReady")); Label(T(savedPin == true ? "ApprovePin" : "ApprovePassword"));
        }
        else
        {
            Label(T("Method"), true);
            var modes = new Forms.FlowLayoutPanel { AutoSize = true, WrapContents = false, Margin = new(0, 0, 0, 8) };
            var password = new Forms.RadioButton { Name = "windowsPassword", Text = T("Password"), AutoSize = true };
            pin.Text = T("Pin"); modes.Controls.AddRange([password, pin]); area.Controls.Add(modes);
            var fieldName = Label("", true);
            secret.Dock = Forms.DockStyle.None; secret.Width = 488; area.Controls.Add(secret);
            var hint = Label(correcting ? T("CheckLogin") : UiText.Format(T("LocalOnly"), machine)); hint.ForeColor = Color.DimGray;
            void Update()
            {
                fieldName.Text = secret.AccessibleName = T(IsPin ? "PinLabel" : "PasswordLabel");
                secret.PlaceholderText = savedPin == IsPin ? T("AlreadySaved") : "";
                primary.Enabled = secret.TextLength > 0 || savedPin == IsPin;
            }
            pin.CheckedChanged += (_, _) => { secret.Clear(); Update(); };
            secret.TextChanged += (_, _) => Update();
            if (savedPin == true) pin.Checked = true; else password.Checked = true;
            Update();
        }
        var cancel = new Forms.Button { Text = UiText.Cancel, MinimumSize = new(118, 42), DialogResult = Forms.DialogResult.Cancel };
        primary.DialogResult = Forms.DialogResult.OK;
        var footer = new Forms.FlowLayoutPanel { Dock = Forms.DockStyle.Bottom, Height = 66, FlowDirection = Forms.FlowDirection.RightToLeft,
            Padding = new(10, 8, 10, 8), WrapContents = false, BackColor = Color.FromArgb(248, 249, 250) };
        footer.Controls.AddRange([primary, cancel]); Controls.Add(area); Controls.Add(footer);
        CancelButton = cancel; AcceptButton = cancel;
        Shown += (_, _) => { if (approve) cancel.Focus(); else secret.Focus(); };
        AppTheme.Apply(this);
    }
    protected override void Dispose(bool disposing) { if (disposing) secret.Clear(); base.Dispose(disposing); }
}
