using System.Drawing.Drawing2D;
#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
#endif
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal sealed class RestartSignInForm : Forms.Form
{
    private const int DialogWidth = 525, CaptionHeight = 32, FooterHeight = 64;
    private static readonly Color Teal = Color.FromArgb(0, 124, 130);
    private static readonly Color LightCanvas = Color.FromArgb(245, 250, 252);
    private static readonly Font HeadingFont = new("Segoe UI", 20, FontStyle.Bold);
    private static readonly Font StatusFont = new("Segoe UI", 12.5f, FontStyle.Bold);
    private static readonly Font SectionFont = new("Segoe UI", 13, FontStyle.Bold);
    private static readonly Font RowHeadingFont = new("Segoe UI", 11, FontStyle.Bold);
    private static readonly Font HintFont = new("Segoe UI", 10);
    private static readonly Font CaptionFont = new("Segoe UI", 10.5f);
    private static readonly Font ActionFont = new("Segoe UI", 11.5f);
    private readonly Forms.Panel viewport = new() { AutoScroll = true };
    private readonly Forms.Panel content = new();
    private readonly Forms.Panel editor = new() { Name = "restartSignInEditor", TabIndex = 1 };
    private readonly Forms.Panel field;
    private readonly Forms.TextBox secret = new() { Name = "windowsSecret", UseSystemPasswordChar = true, MaxLength = 512, BorderStyle = Forms.BorderStyle.None };
    private readonly Forms.RadioButton pin = new MethodRadio { Name = "windowsPin", TabIndex = 0 };
    private readonly Forms.RadioButton password = new MethodRadio { Name = "windowsPassword", TabIndex = 1 };
    private readonly WorkspaceLabel title = Label("restartSignInTitle", HeadingFont), saved = Label("savedSignInStatus", StatusFont);
    private readonly WorkspaceLabel after = Label("afterRestartHeading", SectionFont);
    private readonly WorkspaceLabel unlocked = Label("previouslyUnlocked", RowHeadingFont), locked = Label("previouslyLocked", RowHeadingFont);
    private readonly WorkspaceLabel unlockedResult = Label("unlockedRestartOutcome"), lockedResult = Label("lockedRestartOutcome");
    private readonly WorkspaceLabel method = Label("restartSignInMethod"), entryLabel = Label("restartSignInValueLabel");
    private readonly WorkspaceLabel hint = Label("restartSignInHint", HintFont);
    private readonly Forms.Button change, primary, cancel, close;
    private readonly bool? savedPin;
    private bool expanded, arranging, ready;
    private Size roundedSize, primaryRoundedSize;

    internal (string Value, bool IsPin)? Replacement =>
        expanded && secret.TextLength != 0 ? (secret.Text, pin.Checked) : null;

    internal RestartSignInForm(string machine, bool? savedPin)
    {
        this.savedPin = savedPin;
#if RD_NATIVE_DESKTOP
        Advance(DialogEvent.Open);
        string statusKey = Key(view.Status), hintKey = Key(view.Hint), changeKey = Key(view.Change);
#else
        string statusKey = savedPin switch { true => "SavedPin", false => "SavedPassword", _ => "NoSavedSignIn" };
        string hintKey = savedPin switch { true => "KeepPin", false => "KeepPassword", _ => "WithoutCredential" };
        string changeKey = savedPin.HasValue ? "ChangeSavedSignIn" : "AddSavedSignIn";
#endif
        Text = "Remote Debugger";
        Name = "prepareWindowsSignIn";
        StartPosition = Forms.FormStartPosition.CenterParent;
        FormBorderStyle = Forms.FormBorderStyle.None;
        MaximizeBox = MinimizeBox = false;
        ShowInTaskbar = false;
        DoubleBuffered = true;
        AutoScaleMode = Forms.AutoScaleMode.None;
        Font = new("Segoe UI", 11);
        BackColor = LightCanvas;
        ForeColor = Color.FromArgb(20, 31, 42);
        ClientSize = new(DialogWidth, 342);

        title.Text = UiText.Format(T("RestartTitle"), machine);
        saved.Text = UiText.Format(T(statusKey), Environment.MachineName);
        after.Text = T("AfterRestart");
        unlocked.Text = T("PreviouslyUnlocked");
        locked.Text = T("PreviouslyLocked");
        lockedResult.Text = T("LockedResult");
        method.Text = T("Method");
        hint.Text = T(hintKey);
        hint.ForeColor = Color.FromArgb(98, 108, 119);
        pin.Text = T("Pin");
        password.Text = T("Password");
        ResetMethod();
        pin.CheckedChanged += (_, _) => { secret.Clear(); UpdateEditor(); };
        secret.TextChanged += (_, _) => UpdateOutcome();

        field = ConnectionField.Wrap(secret, 34, AppTheme.Dark ? Color.FromArgb(25, 25, 25) : null,
            AppTheme.Dark ? Color.FromArgb(0, 224, 233) : null);
        field.Dock = Forms.DockStyle.None;
        field.TabIndex = 2;
        editor.Controls.AddRange([method, pin, password, entryLabel, field, hint]);

        change = Button("changeSavedSignIn", T(changeKey), LightCanvas, ForeColor);
        change.TextAlign = ContentAlignment.MiddleLeft;
        change.TabIndex = 0;
        change.Paint += (_, e) =>
        {
            e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
            int x = change.Width - Px(13), y = change.Height / 2, direction = expanded ? -1 : 1;
            using var stroke = new Pen(change.ForeColor, Px(1.2f));
            e.Graphics.DrawLines(stroke, new Point[] { new(x, y - direction * Px(2)), new(x + Px(4), y + direction * Px(2)),
                new(x + Px(8), y - direction * Px(2)) });
        };
        change.Click += (_, _) =>
        {
#if RD_NATIVE_DESKTOP
            Advance(DialogEvent.Toggle);
            SetExpanded(view.Expanded != 0);
#else
            SetExpanded(!expanded);
#endif
            if (expanded) secret.Focus(); else change.Focus();
        };

        cancel = Button("cancelRestartSignIn", UiText.Cancel, Color.White, ForeColor, Forms.DialogResult.Cancel);
        cancel.Font = ActionFont;
        cancel.Paint += (_, e) =>
        {
            using var outline = new Pen(AppTheme.Dark ? AppTheme.Text : Color.FromArgb(115, 123, 133), 1.35f * DeviceDpi / 96);
            using var path = ControlRegions.RoundedPath(new(1, 1, cancel.Width - 2, cancel.Height - 2), Px(1.3f));
            e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
            e.Graphics.DrawPath(outline, path);
        };
        cancel.TabIndex = 1;
        primary = Button("restartWithSignIn", UiText.Get("RestartPcAction"), Teal, Color.White, Forms.DialogResult.OK);
        primary.Font = ActionFont;
        primary.TabIndex = 2;
        close = Button("closeRestartSignIn", "", CaptionColor, CaptionInk, Forms.DialogResult.Cancel);
        close.AccessibleName = UiText.Close;
        close.TabStop = false;
        close.Paint += (_, e) => UiGlyph.Draw(e.Graphics, UiGlyph.Close,
            new((close.Width - Px(13)) / 2, (close.Height - Px(13)) / 2, Px(13), Px(13)), CaptionInk);
        close.Click += (_, _) => Close();

        content.Controls.AddRange([title, saved, after, unlocked, unlockedResult, locked, lockedResult, change, editor]);
        content.Paint += PaintContent;
        viewport.Controls.Add(content);
        Controls.AddRange([viewport, cancel, primary, close]);
        CancelButton = cancel;
        AcceptButton = cancel;
        ActiveControl = cancel;
        ready = true;
        AppTheme.Apply(this);
#if RD_NATIVE_DESKTOP
        SetExpanded(view.Expanded != 0);
#else
        SetExpanded(!savedPin.HasValue);
#endif
        Shown += (_, _) =>
        {
            PerformLayout();
            if (expanded) secret.Focus();
        };
    }

    private static string T(string name) => UiText.Get("Attended" + name);
    private int Px(float value) => (int)Math.Round(value * DeviceDpi / 96f);
    private static Color CaptionColor => AppTheme.Dark ? Color.FromArgb(21, 30, 48) : Color.FromArgb(232, 238, 246);
    private static Color CaptionInk => AppTheme.Dark ? AppTheme.Text : Color.FromArgb(20, 31, 42);

    private static WorkspaceLabel Label(string name, Font? font = null)
    {
        var label = new WorkspaceLabel { Name = name, TextAlign = ContentAlignment.MiddleLeft };
        if (font != null) label.Font = font;
        return label;
    }

    private static Forms.Button Button(string name, string text, Color background, Color ink, Forms.DialogResult result = Forms.DialogResult.None) =>
        new() { Name = name, Text = text, BackColor = background, ForeColor = ink, DialogResult = result, Cursor = Forms.Cursors.Hand,
            UseMnemonic = false, UseVisualStyleBackColor = false, FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderSize = 0 } };

#if RD_NATIVE_DESKTOP
    private enum DialogEvent { Open, Toggle, Refresh }
    [StructLayout(LayoutKind.Sequential)]
    private struct View
    {
        internal int Expanded, Pin;
        internal nint Status, Hint, Change, Label, Outcome;
    }

    private delegate void Step(ref View state, int saved, DialogEvent action, int pin, int filled);
    private static readonly Step Next = NativeFrames.Export<Step>("rd_restart_dialog");
    private View view;
    private static string Key(nint key) => Marshal.PtrToStringUTF8(key) ?? throw new InvalidDataException();
    private void Advance(DialogEvent action) =>
        Next(ref view, savedPin switch { true => 2, false => 1, _ => 0 }, action, pin.Checked ? 1 : 0, secret.TextLength != 0 ? 1 : 0);
    private void ResetMethod()
    {
        if (view.Pin != 0) pin.Checked = true; else password.Checked = true;
    }
#else
    private void ResetMethod()
    {
        if (savedPin == true) pin.Checked = true; else password.Checked = true;
    }
#endif

    private void SetExpanded(bool value)
    {
        expanded = value;
        if (!value) { secret.Clear(); ResetMethod(); }
        editor.Visible = value;
        UpdateEditor();
        PerformLayout();
        Invalidate();
    }

#if RD_NATIVE_DESKTOP
    private void UpdateEditor()
    {
        UpdateOutcome();
        entryLabel.Text = secret.AccessibleName = T(Key(view.Label));
    }

    private void UpdateOutcome()
    {
        Advance(DialogEvent.Refresh);
        unlockedResult.Text = T(Key(view.Outcome));
    }
#else
    private void UpdateEditor()
    {
        entryLabel.Text = secret.AccessibleName = T(pin.Checked
            ? (savedPin.HasValue ? "NewPinLabel" : "PinLabel")
            : (savedPin.HasValue ? "NewPasswordLabel" : "PasswordLabel"));
        UpdateOutcome();
    }

    private void UpdateOutcome() => unlockedResult.Text = T(savedPin.HasValue || Replacement != null ? "AutomaticResult" : "LockedResult");
#endif

    private int HeightFor(WorkspaceLabel label, int width, int minimum) =>
        Math.Max(Px(minimum), label.GetPreferredSize(new(Math.Max(1, width), 0)).Height);

    private int Place(WorkspaceLabel label, int x, int y, int width, int minimum)
    {
        label.SetBounds(x, y, width, HeightFor(label, width, minimum));
        return label.Bottom;
    }

    private int LayoutContent(int width)
    {
        int left = Px(22), right = width - Px(20), usable = right - left;
        int y = Place(title, left, Px(12), usable, 35) + Px(9);
        int savedInset = savedPin.HasValue ? Px(31) : 0;
        y = Place(saved, left + savedInset, y, usable - savedInset, 26) + Px(11);
        y = Place(after, left, y, usable, 28) + Px(6);
        int resultX = left + usable / 2 + Px(5);
        foreach (var (condition, outcome) in new[] { (unlocked, unlockedResult), (locked, lockedResult) })
        {
            int conditionX = left + Px(3), conditionWidth = resultX - conditionX - Px(8);
            int rowHeight = Math.Max(HeightFor(condition, conditionWidth, 31), HeightFor(outcome, right - resultX, 31));
            condition.SetBounds(conditionX, y + 1, conditionWidth, rowHeight - 1);
            outcome.SetBounds(resultX, y + 1, right - resultX, rowHeight - 1);
            y += rowHeight;
        }
        int changeWidth = Forms.TextRenderer.MeasureText(change.Text, change.Font, Size.Empty, Forms.TextFormatFlags.NoPadding).Width + Px(22);
        change.SetBounds(left - Px(5), y + Px(10), Math.Min(usable, changeWidth), Px(29));
        if (!expanded) return change.Bottom + Px(16);

        y = Place(method, 0, 0, usable, 26) + Px(2);
        int passwordLeft = Math.Max(Px(86), Forms.TextRenderer.MeasureText(pin.Text, pin.Font, Size.Empty, Forms.TextFormatFlags.NoPadding).Width + Px(34));
        pin.SetBounds(0, y, passwordLeft - Px(4), Px(23));
        password.SetBounds(passwordLeft, y, usable - passwordLeft, Px(23));
        y = Place(entryLabel, 0, pin.Bottom + Px(11), usable, 26) + Px(3);
        field.SetBounds(0, y, Math.Min(Px(284), usable), Px(34));
        // The editor inset remains proportional when the window is scaled by Windows.
        secret.SetBounds(Px(10), (field.Height - secret.PreferredHeight) / 2, field.Width - Px(20), secret.PreferredHeight);
        y = Place(hint, 0, field.Bottom + Px(5), usable, 23);
        editor.SetBounds(left + Px(2), change.Bottom + Px(7), usable, y);
        return editor.Bottom + Px(37);
    }

    protected override void OnLayout(Forms.LayoutEventArgs e)
    {
        base.OnLayout(e);
        if (!ready || arranging) return;
        arranging = true;
        try
        {
            Rectangle workArea = IsHandleCreated ? Forms.Screen.FromControl(this).WorkingArea : Rectangle.Empty;
            int width = workArea.IsEmpty ? Px(DialogWidth) : Math.Min(Px(DialogWidth), workArea.Width);
            int chromeHeight = Px(CaptionHeight + FooterHeight), bodyWidth = width - 2;
            int contentHeight = LayoutContent(bodyWidth);
            int maxHeight = workArea.IsEmpty ? int.MaxValue : Math.Max(Px(160), workArea.Height);
            if (contentHeight + chromeHeight > maxHeight)
                contentHeight = LayoutContent(bodyWidth -= Forms.SystemInformation.VerticalScrollBarWidth);
            int height = Math.Min(maxHeight, contentHeight + chromeHeight);
            if (ClientSize != new Size(width, height)) ClientSize = new(width, height);
            if (!workArea.IsEmpty && Visible)
                Location = new(Math.Clamp(Left, workArea.Left, Math.Max(workArea.Left, workArea.Right - Width)),
                    Math.Clamp(Top, workArea.Top, Math.Max(workArea.Top, workArea.Bottom - Height)));
            viewport.SetBounds(1, Px(CaptionHeight), width - 2, height - chromeHeight);
            content.Size = new(bodyWidth, contentHeight);
            viewport.AutoScrollMinSize = new(0, contentHeight);
            close.SetBounds(width - Px(35), 2, Px(32), Px(CaptionHeight) - 2);
            int buttonY = height - Px(FooterHeight - 14);
            int primaryWidth = Math.Max(Px(108), Forms.TextRenderer.MeasureText(primary.Text, primary.Font).Width + Px(16));
            int cancelWidth = Math.Max(Px(101), Forms.TextRenderer.MeasureText(cancel.Text, cancel.Font).Width + Px(16));
            primary.SetBounds(width - Px(14) - primaryWidth, buttonY, primaryWidth, Px(34));
            cancel.SetBounds(primary.Left - Px(6) - cancelWidth, buttonY, cancelWidth, Px(34));
            ControlRegions.ApplyRounded(primary, ref primaryRoundedSize, Px(2));
            ControlRegions.ApplyRounded(this, ref roundedSize, Px(8));
            content.Invalidate();
        }
        finally { arranging = false; }
    }

    protected override void OnDpiChanged(Forms.DpiChangedEventArgs e)
    {
        base.OnDpiChanged(e);
        PerformLayout();
    }

    private void PaintContent(object? sender, Forms.PaintEventArgs e)
    {
        if (savedPin.HasValue)
        {
            int size = Px(21);
            UiGlyph.Draw(e.Graphics, UiGlyph.CheckCircle, new(Px(22), saved.Top + (saved.Height - size) / 2, size, size), Teal);
        }
        using var line = new Pen(AppTheme.Dark ? Color.FromArgb(96, 96, 96) : Color.FromArgb(190, 199, 206));
        int x = Px(22), right = content.Width - Px(20);
        foreach (int y in new[] { unlocked.Top - 1, locked.Top - 1, locked.Bottom })
            e.Graphics.DrawLine(line, x, y, right, y);
    }

    protected override void OnPaint(Forms.PaintEventArgs e)
    {
        base.OnPaint(e);
        if (!ready) return;
        var graphics = e.Graphics;
        using var caption = new SolidBrush(CaptionColor);
        using var footer = new SolidBrush(AppTheme.Dark ? Color.FromArgb(39, 39, 39) : Color.FromArgb(235, 241, 246));
        int footerY = ClientSize.Height - Px(FooterHeight);
        graphics.FillRectangle(caption, 0, 0, Width, Px(CaptionHeight));
        graphics.FillRectangle(footer, 0, footerY, Width, Px(FooterHeight));
        using var divider = new Pen(AppTheme.Dark ? Color.FromArgb(56, 56, 56) : Color.FromArgb(204, 213, 221));
        graphics.DrawLine(divider, 0, footerY, Width, footerY);
        Forms.TextRenderer.DrawText(graphics, Text, CaptionFont, new Rectangle(Px(11), 0, close.Left - Px(15), Px(CaptionHeight)), CaptionInk,
            Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix | Forms.TextFormatFlags.SingleLine);
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using var edge = new Pen(AppTheme.Dark ? Color.FromArgb(92, 93, 96) : Color.FromArgb(152, 166, 181));
        using var border = ControlRegions.RoundedPath(new(.6f, .6f, Width - 1.2f, Height - 1.2f), Px(8));
        graphics.DrawPath(edge, border);
    }

    protected override void WndProc(ref Forms.Message message)
    {
        base.WndProc(ref message);
        if (!ready || message.Msg != 0x84 /* WM_NCHITTEST */ || message.Result != 1 /* HTCLIENT */) return;
        long position = message.LParam.ToInt64();
        var point = PointToClient(new(unchecked((short)position), unchecked((short)(position >> 16))));
        if (point.Y < Px(CaptionHeight) && point.X < close.Left) message.Result = 2; // HTCAPTION
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) secret.Clear();
        base.Dispose(disposing);
    }

    private sealed class MethodRadio : Forms.RadioButton
    {
        protected override void OnPaint(Forms.PaintEventArgs e)
        {
            if (Forms.SystemInformation.HighContrast) { base.OnPaint(e); return; }
            var graphics = e.Graphics;
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            float scale = DeviceDpi / 96f, size = 16 * scale, top = (Height - size) / 2;
            var circle = new RectangleF(scale, top, size, size);
            if (Checked)
            {
                using var fill = new SolidBrush(Teal);
                graphics.FillEllipse(fill, circle);
                graphics.FillEllipse(Brushes.White, RectangleF.Inflate(circle, -5 * scale, -5 * scale));
            }
            using var ring = new Pen(ForeColor, 1.2f * scale);
            graphics.DrawEllipse(ring, circle);
            var text = Rectangle.FromLTRB((int)(26 * scale), 0, Width, Height);
            Forms.TextRenderer.DrawText(graphics, Text, Font, text, ForeColor,
                Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix);
            if (Focused && ShowFocusCues) Forms.ControlPaint.DrawFocusRectangle(graphics, text);
        }
    }
}
