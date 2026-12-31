#if !RD_NATIVE_DESKTOP
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// Both maintenance steps share one keyboard-accessible, DPI-scaled modal shell.
internal abstract class MaintenanceDialog : Forms.Form
{
    protected static readonly Color Ink = Color.FromArgb(13, 20, 54), Muted = Color.FromArgb(74, 92, 136);
    protected readonly CancellationTokenSource Lifetime = new();
    protected readonly WorkspaceButton Primary, Secondary, FirstTab, SecondTab;
    protected readonly WorkspaceLabel Hint, Status;
    protected readonly Forms.Panel Body = new();
    private readonly Forms.Panel underline, dot;
    protected readonly Forms.ToolTip Tips = new();
    private readonly float scale;
    private readonly Font normal, bold;
    private Size rounded;
    private bool tabsVisible = true;

    protected static string T(string key) => UiText.Get("Maint" + key);
    protected int Px(int units) => (int)Math.Round(units * scale);
    protected Font Face(float pixels, bool strong = false) => new("Segoe UI", pixels * scale,
        strong ? FontStyle.Bold : FontStyle.Regular, GraphicsUnit.Pixel);
    protected TControl Place<TControl>(TControl control, int x, int y, int w, int h, Forms.Control? parent = null)
        where TControl : Forms.Control
    {
        control.SetBounds(Px(x), Px(y), Px(w), Px(h));
        (parent ?? this).Controls.Add(control);
        return control;
    }
    protected WorkspaceLabel Caption(string name, string text, int x, int y, int width, int height,
        bool wrap = false, Forms.Control? parent = null) =>
        Place(new WorkspaceLabel { Name = name, Text = text, AutoEllipsis = true, WrapText = wrap,
            TextAlign = ContentAlignment.MiddleLeft, ForeColor = Ink }, x, y, width, height, parent);
    protected WorkspaceButton ActionButton(string name, string text, int x, int y, int width, int height,
        bool solid = false, bool border = false, Forms.Control? parent = null) =>
        Place(new WorkspaceButton { Name = name, Text = text, UseMnemonic = false, ForeColor = solid ? Color.White : Ink,
            BackColor = solid ? Color.FromArgb(0, 151, 171) : Color.White,
            GradientEnd = solid ? Color.FromArgb(0, 106, 130) : Color.Empty, FlatStyle = Forms.FlatStyle.Flat,
            FlatAppearance = { BorderSize = border ? 1 : 0, BorderColor = Color.FromArgb(186, 197, 217) } },
            x, y, width, height, parent);

    protected MaintenanceDialog(Forms.Form owner, string title, string target, string glyph, string first, string second)
    {
        var area = Forms.Screen.FromControl(owner).WorkingArea;
        scale = Math.Min(owner.DeviceDpi / 96f, Math.Min((area.Height - 24) / 724f, (area.Width - 24) / 674f));
        Text = title + " · " + target;
        FormBorderStyle = Forms.FormBorderStyle.None;
        AutoScaleMode = Forms.AutoScaleMode.None;
        ShowInTaskbar = false;
        StartPosition = Forms.FormStartPosition.Manual;
        ClientSize = new(Px(674), Px(724));
        BackColor = Color.White;
        Font = normal = Face(21);
        bold = Face(21, true);
        ControlRegions.ApplyRounded(this, ref rounded, Px(10));
        Place(UiGlyph.Icon(glyph, 58, Ink), 28, 31, 58, 58);
        Caption("dialogTitle", title, 108, 27, 482, 44).Font = Face(30, true);
        var subtitle = Caption("dialogTarget", target, 108, 69, 506, 33);
        subtitle.ForeColor = Muted;
        Tips.SetToolTip(subtitle, target);
        var close = ActionButton("dismiss", "", 612, 20, 42, 42);
        close.Glyph = UiGlyph.Close;
        close.AccessibleName = UiText.Get("Close");
        close.DialogResult = Forms.DialogResult.Cancel;
        int split = Math.Max(174, 73 + (int)(Forms.TextRenderer.MeasureText(first, bold).Width / scale));
        FirstTab = ActionButton("firstTab", first, 35, 122, split - 35, 50);
        SecondTab = ActionButton("secondTab", second, split + 6, 122, Math.Max(222, 42 +
            (int)(Forms.TextRenderer.MeasureText(second, bold).Width / scale)), 50);
        FirstTab.DisclosureStyle = SecondTab.DisclosureStyle = true;
        underline = Place(new Forms.Panel { BackColor = AppTheme.Accent }, 35, 176, 138, 6);
        Place(Body, 35, 198, 604, 292);
        Place(UiGlyph.Icon(UiGlyph.Info, 34, Muted), 36, 525, 36, 36);
        Hint = Caption("maintenanceHint", "", 96, 499, 542, 91, true);
        Hint.Font = Face(20);
        dot = Place(new Forms.Panel(), 34, 658, 18, 18);
        dot.Paint += (_, e) =>
        {
            e.Graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
            using var brush = new SolidBrush(dot.ForeColor);
            e.Graphics.FillEllipse(brush, 1, 1, dot.Width - 2, dot.Height - 2);
        };
        Status = Caption("maintenanceStatus", "", 65, 634, 264, 65, true);
        Status.ForeColor = Muted;
        Status.Font = Face(19.5f);
        Secondary = ActionButton("secondary", UiText.Get("Close"), 340, 641, 126, 54, border: true);
        Secondary.DialogResult = Forms.DialogResult.Cancel;
        Primary = ActionButton("primary", "", 478, 641, 168, 54, solid: true);
        Secondary.Font = Primary.Font = Face(20);
        Primary.TextChanged += (_, _) =>
        {
            int width = Math.Max(Px(168), Forms.TextRenderer.MeasureText(Primary.Text, Primary.Font).Width + Px(22));
            Primary.SetBounds(Px(646) - width, Primary.Top, width, Primary.Height);
            Secondary.Left = Primary.Left - Px(12) - Secondary.Width;
            Status.Width = Secondary.Left - Px(74);
        };
        CancelButton = Secondary;
        SelectTab(false);
        SetStatus(UiText.Get("Loading"));
    }

    protected void SetTabsVisible(bool value)
    {
        tabsVisible = FirstTab.Visible = SecondTab.Visible = underline.Visible = value;
        Invalidate();
    }

    protected void SelectTab(bool second)
    {
        FirstTab.Font = second ? normal : bold;
        SecondTab.Font = second ? bold : normal;
        FirstTab.ForeColor = second ? Muted : Ink;
        SecondTab.ForeColor = second ? Ink : Muted;
        var active = second ? SecondTab : FirstTab;
        underline.Left = active.Left;
        underline.Width = active.Width;
    }

    protected void SetStatus(string text, bool failed = false, bool done = false, string? detail = null)
    {
        dot.Visible = text.Length != 0;
        Status.Text = text;
        Status.ForeColor = failed ? Color.Firebrick : Muted;
        dot.ForeColor = failed ? Color.Firebrick : done ? AppTheme.Accent : Color.FromArgb(150, 164, 184);
        Tips.SetToolTip(Status, detail ?? text);
        dot.Invalidate();
    }

    protected override void OnPaint(Forms.PaintEventArgs e)
    {
        base.OnPaint(e);
        using var pen = new Pen(AppTheme.Line(Color.FromArgb(205, 215, 229)), Math.Max(1f, scale));
        if (tabsVisible) e.Graphics.DrawLine(pen, Px(35), Px(181), Px(639), Px(181));
        e.Graphics.DrawLine(pen, Px(35), Px(495), Px(639), Px(495));
        e.Graphics.DrawLine(pen, Px(35), Px(608), Px(639), Px(608));
    }

    internal Forms.DialogResult ShowModal(Forms.Form owner)
    {
        AppTheme.Apply(this);
        using var shade = new Forms.Form { FormBorderStyle = Forms.FormBorderStyle.None, ShowInTaskbar = false,
            StartPosition = Forms.FormStartPosition.Manual, Bounds = owner.RectangleToScreen(owner.ClientRectangle),
            BackColor = Color.FromArgb(13, 27, 50), Opacity = .40 };
        var area = Forms.Screen.FromControl(owner).WorkingArea;
        Location = new(Math.Clamp(owner.Left + (owner.Width - Width) / 2, area.Left, area.Right - Width),
            Math.Clamp(owner.Top + (owner.Height - Height) / 2, area.Top, area.Bottom - Height));
        shade.Show(owner);
        return ShowDialog(shade);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing && !Lifetime.IsCancellationRequested)
        {
            Lifetime.Cancel();
            Lifetime.Dispose();
            Tips.Dispose();
            normal.Dispose();
            bold.Dispose();
        }
        base.Dispose(disposing);
    }
}
#endif
