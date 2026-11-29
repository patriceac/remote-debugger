using System.Drawing.Drawing2D;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal sealed class SettingsDialog : Forms.Form
{
    private const int CaptionHeight = 35;
    private static readonly Color CaptionColor = Color.FromArgb(21, 30, 48);
    private static readonly Font CaptionFont = new("Segoe UI", 12.5f, FontStyle.Bold);
    private readonly Forms.ComboBox theme, language;
    private readonly WorkspaceLabel themeLabel = Label("themeLabel", () => UiText.Get("Theme"));
    private readonly WorkspaceLabel languageLabel = Label("languageLabel", () => UiText.Language);
    private readonly Forms.Panel footer = new() { BackColor = Color.White, TabIndex = 2 };
    private readonly WorkspaceButton dismiss = new()
    {
        Name = "closeSettings", FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderSize = 0 },
        ForeColor = Color.White, BackColor = AppTheme.Accent, UseMnemonic = false, DialogResult = Forms.DialogResult.Cancel
    };
    private readonly Forms.Button captionClose = new()
    {
        Name = "closeSettingsCaption", FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderSize = 0 },
        ForeColor = Color.White, BackColor = CaptionColor, TabStop = false, DialogResult = Forms.DialogResult.Cancel
    };
    private Size roundedSize;

    internal SettingsDialog(Forms.ComboBox theme, Forms.ComboBox language)
    {
        this.theme = theme;
        this.language = language;
        Name = "settingsDialog";
        FormBorderStyle = Forms.FormBorderStyle.None;
        MaximizeBox = MinimizeBox = false;
        ShowInTaskbar = false;
        StartPosition = Forms.FormStartPosition.Manual;
        AutoScaleMode = Forms.AutoScaleMode.None;
        DoubleBuffered = true;
        BackColor = Color.FromArgb(245, 250, 252);
        ForeColor = Color.FromArgb(20, 31, 42);
        Font = new Font("Segoe UI", 10.5f);
        theme.TabIndex = 0;
        language.TabIndex = 1;
        TextChanged += (_, _) => captionClose.AccessibleName = UiText.Close;
        this.WithText(() => UiText.Get("Settings"));
        dismiss.WithText(() => UiText.Close);
        captionClose.Paint += (_, e) =>
        {
            int size = (int)Math.Round(18 * captionClose.DeviceDpi / 96f);
            UiGlyph.Draw(e.Graphics, UiGlyph.Close,
                new((captionClose.Width - size) / 2, (captionClose.Height - size) / 2, size, size), Color.White);
        };
        footer.Controls.Add(dismiss);
        footer.Paint += (_, e) =>
        {
            using var line = new Pen(AppTheme.Dark ? Color.FromArgb(84, 84, 84) : Color.FromArgb(204, 213, 221));
            e.Graphics.DrawLine(line, 0, 0, footer.Width, 0);
        };
        Controls.AddRange([themeLabel, theme, languageLabel, language, footer, captionClose]);
        AcceptButton = CancelButton = dismiss;
        LayoutAtDpi(96);
    }

    internal void ShowModal(Forms.Form owner, int horizontalOffset)
    {
        LayoutAtDpi(owner.DeviceDpi);
        AppTheme.Apply(this);
        ActiveControl = dismiss;
        Rectangle bounds = owner.RectangleToScreen(owner.ClientRectangle);
        Rectangle work = Forms.Screen.FromControl(owner).WorkingArea;
        Location = new(
            Math.Clamp(bounds.Left + (bounds.Width - Width) / 2 + horizontalOffset, work.Left, Math.Max(work.Left, work.Right - Width)),
            Math.Clamp(bounds.Top + (bounds.Height - Height) / 2, work.Top, Math.Max(work.Top, work.Bottom - Height)));
        using var shade = new Forms.Form
        {
            FormBorderStyle = Forms.FormBorderStyle.None, ShowInTaskbar = false, StartPosition = Forms.FormStartPosition.Manual,
            Bounds = bounds, BackColor = Color.Black, Opacity = .15
        };
        shade.Show(owner);
        ShowDialog(shade);
    }

    private static WorkspaceLabel Label(string name, Func<string> text) => new WorkspaceLabel
    {
        Name = name, ForeColor = Color.FromArgb(92, 105, 119), TextAlign = ContentAlignment.MiddleLeft
    }.WithText(text);

    private void LayoutAtDpi(int dpi)
    {
        int Px(int value) => (int)Math.Round(value * dpi / 96f);
        ClientSize = new(Px(410), Px(259));
        int inset = Px(23), fieldWidth = ClientSize.Width - 2 * inset;
        theme.ItemHeight = language.ItemHeight = Px(24);
        themeLabel.SetBounds(inset, Px(56), fieldWidth, Px(20));
        theme.SetBounds(inset, Px(78), fieldWidth, Px(29));
        languageLabel.SetBounds(inset, Px(121), fieldWidth, Px(20));
        language.SetBounds(inset, Px(143), fieldWidth, Px(29));
        captionClose.SetBounds(ClientSize.Width - Px(34), Px(2), Px(26), Px(30));
        footer.SetBounds(1, Px(199), ClientSize.Width - 2, Px(59));
        dismiss.SetBounds(footer.Width - Px(107), Px(14), Px(88), Px(31));
        ControlRegions.ApplyRounded(this, ref roundedSize, Px(8));
    }

    protected override void OnLoad(EventArgs e)
    {
        LayoutAtDpi(DeviceDpi);
        base.OnLoad(e);
    }

    protected override void OnDpiChanged(Forms.DpiChangedEventArgs e)
    {
        base.OnDpiChanged(e);
        BeginInvoke(() => LayoutAtDpi(DeviceDpi));
    }

    protected override void OnPaint(Forms.PaintEventArgs e)
    {
        base.OnPaint(e);
        float scale = DeviceDpi / 96f;
        int header = (int)Math.Round(CaptionHeight * scale);
        using var caption = new SolidBrush(CaptionColor);
        e.Graphics.FillRectangle(caption, 0, 0, Width, header);
        using var divider = new Pen(Color.FromArgb(80, 85, 94), scale);
        e.Graphics.DrawLine(divider, 1, header, Width - 1, header);
        Forms.TextRenderer.DrawText(e.Graphics, Text, CaptionFont,
            new Rectangle((int)Math.Round(14 * scale), 0, captionClose.Left, header), Color.White,
            Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix | Forms.TextFormatFlags.SingleLine);
        e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using var edge = new Pen(Color.FromArgb(153, 158, 165), scale);
        using var border = ControlRegions.RoundedPath(new(.6f * scale, .6f * scale, Width - 1.2f * scale, Height - 1.2f * scale), 8 * scale);
        e.Graphics.DrawPath(edge, border);
    }

    protected override void WndProc(ref Forms.Message message)
    {
        base.WndProc(ref message);
        if (message.Msg != 0x84 /* WM_NCHITTEST */ || message.Result != 1 /* HTCLIENT */) return;
        long position = message.LParam.ToInt64();
        var point = PointToClient(new(unchecked((short)position), unchecked((short)(position >> 16))));
        if (point.Y < CaptionHeight * DeviceDpi / 96f && point.X < captionClose.Left) message.Result = 2; // HTCAPTION
    }
}
