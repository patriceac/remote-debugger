using System.Drawing.Drawing2D;
using System.Windows.Forms;
using System.Xml.Linq;
using RemoteDebugger.Core;
using Media = System.Windows.Media;

namespace RemoteDebugger;

internal sealed class ChatGptPanel : Panel
{
    private readonly Label heading = new() { Text = "ChatGPT", Font = new Font("Segoe UI", 13.5f, FontStyle.Bold), AutoSize = true };
    private readonly Panel messages = new() { Name = "chatTranscript", AutoScroll = true };
    private readonly IconButton settings = new(true) { Name = "chatSettings" };
    private readonly IconButton send = new(false) { Name = "chatSend" };
    private readonly PromptBox prompt = new() { Name = "chatPrompt", BorderStyle = BorderStyle.None, MaxLength = 4000, BackColor = Color.White };
    private readonly WorkspaceButton connect = Command("chatConnect"), approve = Command("chatApprove");
    private readonly ToolTip hints = new();
    private MessageLabel? temporary;
    private Action? approval;
    private bool connected, running, signingIn, arranging;
    private Rectangle composer;

    internal event Action<string>? Submitted;
    internal event Action? Stopped;
    internal event Action? Connect;
    internal event Action<Control>? Settings;

    internal ChatGptPanel()
    {
        Name = "chatGptPanel";
        Visible = false;
        Width = 358;
        Dock = DockStyle.Right;
        DoubleBuffered = true;
        BackColor = Color.White;
        ForeColor = Color.FromArgb(23, 40, 51);
        Font = new Font("Segoe UI", 12.5f);
        Controls.AddRange([heading, messages, settings, prompt, send, connect, approve]);
        settings.Click += (_, _) => Settings?.Invoke(settings);
        connect.Click += (_, _) => Connect?.Invoke();
        send.Click += (_, _) => { if (running) Stopped?.Invoke(); else Submit(); };
        prompt.KeyDown += (_, e) =>
        {
            if (e.KeyCode != Keys.Enter) return;
            e.SuppressKeyPress = true;
            Submit();
        };
        approve.Click += (_, _) =>
        {
            var current = approval;
            Approval(null);
            current?.Invoke();
            FocusComposer();
        };
        messages.ClientSizeChanged += (_, _) => ArrangeMessages();
        Localize();
    }

    private static WorkspaceButton Command(string name) => new()
    {
        Name = name, Visible = false, FlatStyle = FlatStyle.Flat, UseMnemonic = false,
        FlatAppearance = { BorderColor = AppTheme.Accent }, Font = new Font("Segoe UI", 10.5f)
    };

    internal void Localize()
    {
        prompt.AccessibleName = UiText.Get("ChatPrompt");
        prompt.Invalidate();
        settings.AccessibleName = UiText.Get("ChatAccountSettings");
        hints.SetToolTip(settings, settings.AccessibleName);
        connect.Text = UiText.Get(signingIn ? "Cancel" : "ChatConnect");
        send.AccessibleName = UiText.Get(running ? "ChatStop" : "ChatSend");
        hints.SetToolTip(send, send.AccessibleName);
    }

    internal void FocusComposer()
    {
        if (connected) prompt.Focus();
        else connect.Focus();
    }

    private void Submit()
    {
        if (connected && !running && prompt.Text.Trim() is { Length: > 0 } question) Submitted?.Invoke(question);
    }

    internal void Reset(bool signedIn, bool pending = false)
    {
        connected = signedIn && !pending;
        signingIn = pending;
        prompt.Clear();
        prompt.ClearUndo();
        prompt.Visible = send.Visible = connected;
        connect.Visible = !connected;
        settings.Enabled = !pending;
        temporary = null;
        while (messages.Controls.Count > 0) messages.Controls[0].Dispose();
        Running(false);
        if (!connected) Reply(UiText.Get(pending ? "ChatAccountWaiting" : "ChatAccountSharing"));
        PerformLayout();
    }

    internal void ShowQuestion(string text)
    {
        prompt.Clear();
        Running(true);
        Reply(text, user: true);
        FocusComposer();
    }

    private void Running(bool value)
    {
        running = send.Stop = value;
        send.Invalidate();
        Localize();
        Approval(null);
        Invalidate();
    }

    private void Approval(Action? action, string? kind = null)
    {
        approval = action;
        if (action != null)
            approve.Text = UiText.Get("ChatAllow" + (kind switch
            {
                "double_click" => "Double", "right_click" => "Right", "long_press" => "Hold",
                "scroll_up" => "ScrollUp", "scroll_down" => "ScrollDown",
                _ => char.ToUpperInvariant(kind![0]) + kind[1..]
            }));
        approve.Visible = action != null;
        PerformLayout();
    }

    internal void Step(ChatGptStep step)
    {
        Approval(step.Approve, step.Action?.Kind);
        string text = step.Text;
        if (step.Retrying) text = UiText.Get("ChatRetrying");
        else if (string.IsNullOrWhiteSpace(text))
        {
            if (step.Action == null && temporary == null && messages.Controls.Count > 0 &&
                messages.Controls[^1] is MessageLabel { User: false }) return;
            text = UiText.Get(step.Action == null ? "ChatLooking" : "ChatNext");
        }
        if (step.Action is { Text.Length: > 0 } action)
            text += "\n" + UiText.Format(UiText.Get(action.Kind == "key" ? "ChatKey" : "ChatType"), action.Text);
        Reply(text, transient: step.Action == null && (step.Retrying || string.IsNullOrWhiteSpace(step.Text)));
    }

    internal void Finish(string answer)
    {
        Running(false);
        Reply(answer);
    }

    internal void Reply(string text, bool user = false, bool transient = false)
    {
        if (temporary != null) { temporary.Dispose(); temporary = null; }
        if (!user && messages.Controls.Count > 0 && messages.Controls[^1] is MessageLabel { User: false } last && last.Text == text) return;
        var label = new MessageLabel(user) { Text = text, UseMnemonic = false };
        if (transient) temporary = label;
        messages.Controls.Add(label);
        ArrangeMessages();
        messages.ScrollControlIntoView(label);
    }

    private int Px(int units) => (int)Math.Round(units * DeviceDpi / 96.0);

    private void ArrangeMessages()
    {
        if (arranging || !Visible) return;
        arranging = true;
        messages.SuspendLayout();
        try
        {
            int width = Math.Max(Px(40), messages.ClientSize.Width - Px(32));
            int y = messages.AutoScrollPosition.Y;
            foreach (MessageLabel label in messages.Controls)
            {
                int limit = label.User ? width * 3 / 4 : width;
                label.Padding = label.User ? new Padding(Px(12), Px(7), Px(12), Px(8)) : Padding.Empty;
                var size = label.GetPreferredSize(new Size(limit, 0));
                label.SetBounds(Px(16) + (label.User ? width - size.Width : 0), y, size.Width, size.Height);
                y = label.Bottom + Px(label.User ? 17 : 13);
            }
        }
        finally { messages.ResumeLayout(); arranging = false; }
    }

    protected override void OnLayout(LayoutEventArgs e)
    {
        base.OnLayout(e);
        if (Controls.Count < 7) return;
        heading.Location = new(Px(12), Px(7));
        composer = new Rectangle(Px(58), Height - Px(70), Math.Max(Px(80), Width - Px(73)), Px(48));
        settings.SetBounds(Px(8), composer.Y + Px(3), Px(42), Px(42));
        send.SetBounds(composer.Right - Px(42), composer.Top + Px(8), Px(32), Px(32));
        prompt.SetBounds(composer.Left + Px(18), composer.Top + (composer.Height - prompt.PreferredHeight) / 2,
            Math.Max(1, send.Left - composer.Left - Px(22)), prompt.PreferredHeight);
        connect.Bounds = composer;
        approve.SetBounds(Px(16), composer.Top - Px(51), Math.Max(1, Width - Px(32)), Px(38));
        messages.SetBounds(1, Px(49), Width - 1, Math.Max(1, (approval == null ? composer.Top : approve.Top) - Px(61)));
        ArrangeMessages();
        Invalidate();
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        base.OnPaint(e);
        using var edge = new Pen(AppTheme.Line(Color.FromArgb(211, 216, 220)));
        e.Graphics.DrawLine(edge, 0, 0, 0, Height);
        if (!connected || composer.Width <= 0) return;
        e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using var path = ControlRegions.RoundedPath(composer, composer.Height / 2f);
        using var line = new Pen(AppTheme.Dark ? Color.FromArgb(161, 161, 161) : Color.FromArgb(128, 140, 153), DeviceDpi / 96f);
        e.Graphics.DrawPath(line, path);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) hints.Dispose();
        base.Dispose(disposing);
    }

    private sealed class MessageLabel(bool user) : Label
    {
        internal bool User => user;

        protected override void OnPaintBackground(PaintEventArgs e)
        {
            base.OnPaintBackground(e);
            if (!User || Width <= 0 || Height <= 0) return;
            e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using var path = ControlRegions.RoundedPath(ClientRectangle, 14f * DeviceDpi / 96);
            using var brush = new SolidBrush(AppTheme.Dark ? Color.FromArgb(58, 80, 105) : Color.FromArgb(219, 236, 252));
            e.Graphics.FillPath(brush, path);
        }
    }

    // The native placeholder disappears as soon as the composer receives focus.
    private sealed class PromptBox : TextBox
    {
        protected override void WndProc(ref Message m)
        {
            base.WndProc(ref m);
            const int PaintMessage = 0x000F, PrintClient = 0x0318;
            if (m.Msg is not (PaintMessage or PrintClient) || TextLength != 0 || !IsHandleCreated) return;
            using var g = m.Msg == PrintClient ? Graphics.FromHdc(m.WParam) : CreateGraphics();
            var hintFont = TextRenderer.MeasureText(AccessibleName, Font).Width > Width ? SystemFonts.MessageBoxFont : Font;
            TextRenderer.DrawText(g, AccessibleName, hintFont, ClientRectangle,
                AppTheme.Dark ? Color.FromArgb(193, 193, 193) : SystemColors.GrayText,
                TextFormatFlags.NoPrefix | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis);
        }
    }

    private sealed class IconButton : Button
    {
        private readonly bool logo;
        private static readonly Lazy<GraphicsPath> Knot = new(LoadLogo);
        internal bool Stop { get; set; }
        internal IconButton(bool logo)
        {
            this.logo = logo;
            FlatStyle = FlatStyle.Flat;
            FlatAppearance.BorderSize = 0;
            Cursor = Cursors.Hand;
            SetStyle(ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer, true);
        }

        // Reuse the official vector bundled with the Android controller.
        private static GraphicsPath LoadLogo()
        {
            using var asset = typeof(ChatGptPanel).Assembly.GetManifestResourceStream("RemoteDebugger.Assets.ChatGpt.xml")!;
            var data = XDocument.Load(asset).Descendants("path").Single().Attributes().Single(a => a.Name.LocalName == "pathData");
            var path = new GraphicsPath(FillMode.Winding);
            foreach (var figure in Media.Geometry.Parse(data.Value).GetFlattenedPathGeometry(.01, Media.ToleranceType.Absolute).Figures)
            {
                var points = figure.Segments.Cast<Media.PolyLineSegment>().SelectMany(s => s.Points).Prepend(figure.StartPoint);
                path.AddPolygon(points.Select(p => new PointF((float)p.X, (float)p.Y)).ToArray());
            }
            return path;
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            var g = e.Graphics;
            g.Clear(Parent!.BackColor);
            g.SmoothingMode = SmoothingMode.AntiAlias;
            float unit = Math.Min(Width, Height) / 21f;
            g.ScaleTransform(unit, unit);
            if (logo)
            {
                using var ink = new SolidBrush(ForeColor);
                g.FillPath(ink, Knot.Value);
            }
            else
            {
                g.TranslateTransform(-1.5f, -1.5f);
                g.ScaleTransform(24f / 21, 24f / 21);
                using var fill = new SolidBrush(Color.FromArgb(176, 221, 255));
                g.FillEllipse(fill, 1.5f, 1.5f, 18, 18);
                if (Stop) g.FillRectangle(Brushes.Black, 6.8f, 6.8f, 7.4f, 7.4f);
                else
                {
                    using var pen = new Pen(Color.Black, 1.35f) { StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round };
                    g.DrawLine(pen, 10.5f, 6.5f, 10.5f, 15);
                    g.DrawLines(pen, new PointF[] { new(6.6f, 10.2f), new(10.5f, 6.2f), new(14.4f, 10.2f) });
                }
            }
            g.ResetTransform();
            if (Focused && ShowFocusCues) ControlPaint.DrawFocusRectangle(g, ClientRectangle);
        }
    }
}
