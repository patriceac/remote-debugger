using System.Drawing.Drawing2D;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal sealed partial class PowerProgressForm
{
    private const int RestartWidth = 596, RestartHeight = 420, CaptionHeight = 29, FooterHeight = 59;
    private const int CardInset = 14, TrackInset = 31;
    private static readonly int[] StepCenters = [149, 182, 214, 245, 275, 307];
    private static readonly Color RestartCanvas = Color.FromArgb(31, 35, 41);
    private static readonly Color RestartCaption = Color.FromArgb(18, 24, 35);
    private static readonly Color RestartCard = Color.FromArgb(31, 42, 54);
    private static readonly Color RestartActive = Color.FromArgb(44, 60, 79);
    private static readonly Color RestartInk = Color.FromArgb(242, 244, 247);
    private static readonly Color RestartMuted = Color.FromArgb(216, 217, 221);
    private static readonly Color RestartBlue = Color.FromArgb(85, 198, 251);
    private static readonly Font RestartBold = new("Segoe UI", 10.5f, FontStyle.Bold);
    private static readonly Font RestartHeading = new("Segoe UI", 13, FontStyle.Bold);
    private static readonly Font RestartClock = new("Segoe UI", 20.5f, FontStyle.Bold);
    private static readonly Font RestartSmall = new("Segoe UI", 9);
    private Forms.Button restartClose = null!;
    private Forms.Label clockHeading = null!;
    private Forms.Label[] restartSteps = [];
    private string restartExpectation = "";
    private Size roundedRestartSize;
    private int restartStage;
    private float restartProgress;

    private void InitializeRestartLayout(string expectation)
    {
        SuspendLayout();
        restartExpectation = expectation;
        FormBorderStyle = Forms.FormBorderStyle.None;
        ShowInTaskbar = false;
        AutoScaleDimensions = new(96, 96);
        AutoScaleMode = Forms.AutoScaleMode.Dpi;
        ClientSize = new(RestartWidth, RestartHeight);
        BackColor = RestartCanvas;
        ForeColor = RestartInk;
        DoubleBuffered = true;

        clockHeading = new RestartLabel { Name = "powerState", Font = RestartHeading };
        Place(clockHeading, "", new(32, 46, 398, 32));
        countdown.Font = RestartClock;
        countdown.ForeColor = RestartBlue;
        countdown.TextAlign = ContentAlignment.MiddleRight;
        Place(countdown, "", new(410, 42, 156, 38));
        countdown.Anchor = Forms.AnchorStyles.Top | Forms.AnchorStyles.Right;

        status.Name = "restartNote";
        status.ForeColor = RestartMuted;
        status.MaximumSize = Size.Empty;
        Place(status, expectation, new(18, 102, 560, 28));

        string[] labels = [UiText.PreparingPowerOperation, UiText.RestartRequestAccepted, UiText.WaitingForRemotePc,
            UiText.WindowsSignIn, UiText.RestoringSupport, UiText.Get("RestartDesktopReady")];
        restartSteps = new Forms.Label[labels.Length];
        for (int i = 0; i < labels.Length; i++)
        {
            restartSteps[i] = new RestartLabel { Name = "restartStep" + (i + 1) };
            Place(restartSteps[i], labels[i], new(57, StepCenters[i] - 13, 515, 24));
        }
        Place(new RestartLabel { ForeColor = RestartMuted, Font = RestartSmall },
            UiText.Get("RestartDesktopVerification"), new(59, 311, 514, 20));

        cancel.AutoSize = false;
        cancel.BackColor = RestartCanvas;
        cancel.UseVisualStyleBackColor = false;
        cancel.FlatStyle = Forms.FlatStyle.Flat;
        cancel.FlatAppearance.BorderSize = 0;
        cancel.FlatAppearance.MouseOverBackColor = RestartActive;
        cancel.FlatAppearance.MouseDownBackColor = RestartCard;
        cancel.Bounds = new(494, 375, 88, 31);
        cancel.Anchor = Forms.AnchorStyles.Bottom | Forms.AnchorStyles.Right;
        cancel.Paint += (_, e) => Round(e.Graphics, new(.6f, .6f, cancel.Width - 1.2f, cancel.Height - 1.2f),
            Px(2.5f), null, cancel.Enabled ? RestartInk : RestartMuted, 1.25f * DeviceDpi / 96f);
        Controls.Add(cancel);
        CancelButton = cancel;
        cancel.DialogResult = Forms.DialogResult.None;

        restartClose = new Forms.Button
        {
            Name = "closePowerProgress", AccessibleName = UiText.Close, TabStop = false,
            Bounds = new(565, 1, 29, CaptionHeight - 2), Anchor = Forms.AnchorStyles.Top | Forms.AnchorStyles.Right,
            FlatStyle = Forms.FlatStyle.Flat, BackColor = RestartCaption, UseVisualStyleBackColor = false
        };
        restartClose.FlatAppearance.BorderSize = 0;
        restartClose.FlatAppearance.MouseOverBackColor = RestartActive;
        restartClose.FlatAppearance.MouseDownBackColor = RestartCard;
        restartClose.Paint += (_, e) =>
        {
            int size = Px(14);
            UiGlyph.Draw(e.Graphics, UiGlyph.Close, new((restartClose.Width - size) / 2, (restartClose.Height - size) / 2, size, size), RestartMuted);
        };
        restartClose.Click += (_, _) => CancelOrClose();
        Controls.Add(restartClose);

        Paint += PaintRestartLayout;
        void RoundWindow() => ControlRegions.ApplyRounded(this, ref roundedRestartSize, Px(9));
        Resize += (_, _) => RoundWindow();
        HandleCreated += (_, _) => RoundWindow();
        RenderRestartStage(0, UiText.PreparingPowerOperation);
        ResumeLayout(true);
    }

    private void Place(Forms.Label label, string text, Rectangle bounds)
    {
        label.AutoSize = false;
        label.Text = text;
        label.Bounds = bounds;
        label.BackColor = Color.Transparent;
        label.UseMnemonic = false;
        if (label.TextAlign != ContentAlignment.MiddleRight) label.TextAlign = ContentAlignment.MiddleLeft;
        Controls.Add(label);
    }

    private int Px(float value) => (int)Math.Round(value * DeviceDpi / 96f);

    private void FitRestartButton()
    {
        int width = Math.Max(Px(88), Forms.TextRenderer.MeasureText(cancel.Text, cancel.Font).Width + Px(18));
        cancel.SetBounds(ClientSize.Width - Px(CardInset) - width, cancel.Top, width, cancel.Height);
    }

    private void RenderRestartStage(int stage, string message)
    {
        restartStage = stage;
        clockHeading.Text = stage switch
        {
            0 => UiText.PreparingPowerOperation,
            1 => UiText.Get("RestartingIn"),
            6 => UiText.Get("RestartDesktopReady"),
            _ => UiText.Get("RestartReconnectClock")
        };
        status.Text = stage < 3 ? restartExpectation : stage == 3 ? message : "";
        for (int i = 0; i < restartSteps.Length; i++)
        {
            restartSteps[i].Font = i == stage ? RestartBold : Font;
            restartSteps[i].ForeColor = i <= stage ? RestartInk : RestartMuted;
        }
        if (Finished) restartProgress = 1;
        Invalidate();
    }

    private void RenderRestartClock(TimeSpan remaining)
    {
        countdown.Text = deadline == null ? "" : TimeSpan.FromSeconds(Math.Ceiling(remaining.TotalSeconds))
            .ToString(powerCountdown ? @"mm\:ss" : @"hh\:mm\:ss");
        restartProgress = deadlineDuration > TimeSpan.Zero ? (float)Math.Clamp(remaining / deadlineDuration, 0, 1) : 0;
        Invalidate(new Rectangle(Px(TrackInset - 2), Px(78), ClientSize.Width - Px((TrackInset - 2) * 2), Px(11)));
    }

    protected override void WndProc(ref Forms.Message message)
    {
        base.WndProc(ref message);
        const int hitTest = 0x84, clientArea = 1, caption = 2;
        if (!restart || message.Msg != hitTest || message.Result != clientArea) return;
        long coordinates = message.LParam.ToInt64();
        var point = PointToClient(new(unchecked((short)coordinates), unchecked((short)(coordinates >> 16))));
        if (point.Y < Px(CaptionHeight) && point.X < restartClose.Left) message.Result = caption;
    }

    private void PaintRestartLayout(object? sender, Forms.PaintEventArgs e)
    {
        var graphics = e.Graphics;
        var state = graphics.Save();
        float scale = DeviceDpi / 96f, width = ClientSize.Width / scale, height = ClientSize.Height / scale;
        graphics.ScaleTransform(scale, scale);
        using var caption = new SolidBrush(RestartCaption);
        using var divider = new Pen(Color.FromArgb(66, 71, 78));
        graphics.FillRectangle(caption, 0, 0, width, CaptionHeight);
        graphics.DrawLine(divider, 0, CaptionHeight, width, CaptionHeight);
        graphics.DrawLine(divider, 0, height - FooterHeight, width, height - FooterHeight);
        UiGlyph.Draw(graphics, UiGlyph.Computer, new(9, 6, 18, 18), RestartInk);

        Round(graphics, new(CardInset + .5f, 42, width - 2 * CardInset - 1, 55), 7, RestartCard, Color.FromArgb(96, 113, 131));
        var track = new RectangleF(TrackInset, 79.5f, width - 2 * TrackInset, 7);
        Round(graphics, track, 3.5f, Color.FromArgb(43, 71, 98));
        if (restartProgress > 0) Round(graphics, track with { Width = track.Width * restartProgress }, 3.5f, RestartBlue);

        if (restartStage < restartSteps.Length)
            Round(graphics, new(CardInset, StepCenters[restartStage] - 14.5f, width - 2 * CardInset, 29), 5, RestartActive);
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        const int markerX = 35;
        using var stem = new Pen(Color.FromArgb(146, 148, 151), 1.15f);
        graphics.DrawLine(stem, markerX, StepCenters[0], markerX, StepCenters[^1]);
        for (int i = 0; i < StepCenters.Length; i++)
        {
            int y = StepCenters[i];
            if (i < restartStage)
                UiGlyph.Draw(graphics, UiGlyph.CheckCircle, new(markerX - 8, y - 8, 17, 17), Color.FromArgb(55, 175, 246));
            else if (i == restartStage)
            {
                using var fill = new SolidBrush(RestartActive);
                using var blue = new SolidBrush(RestartBlue);
                using var ring = new Pen(RestartBlue, 1.65f);
                graphics.FillEllipse(fill, markerX - 8.5f, y - 8.5f, 17, 17);
                graphics.DrawEllipse(ring, markerX - 8.5f, y - 8.5f, 17, 17);
                graphics.FillEllipse(blue, markerX - 3.7f, y - 3.7f, 7.4f, 7.4f);
            }
            else
            {
                using var fill = new SolidBrush(RestartCanvas);
                using var ring = new Pen(Color.FromArgb(187, 189, 193), 1.35f);
                graphics.FillEllipse(fill, markerX - 5.7f, y - 5.7f, 11.4f, 11.4f);
                graphics.DrawEllipse(ring, markerX - 5.7f, y - 5.7f, 11.4f, 11.4f);
            }
        }
        Round(graphics, new(.5f, .5f, width - 1, height - 1), 8.5f, null, Color.FromArgb(74, 87, 104));
        graphics.Restore(state);
        Forms.TextRenderer.DrawText(graphics, Text, Font, new Rectangle(Px(34), 0, Px(400), Px(CaptionHeight)), RestartInk,
            Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix |
            Forms.TextFormatFlags.PreserveGraphicsTranslateTransform | Forms.TextFormatFlags.PreserveGraphicsClipping);
    }

    private static void Round(Graphics graphics, RectangleF bounds, float radius, Color? fill, Color? line = null, float lineWidth = 1)
    {
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using var path = ControlRegions.RoundedPath(bounds, radius);
        if (fill is { } surface) { using var brush = new SolidBrush(surface); graphics.FillPath(brush, path); }
        if (line is { } edge) { using var pen = new Pen(edge, lineWidth); graphics.DrawPath(pen, path); }
    }

    private sealed class RestartLabel : Forms.Label
    {
        protected override void OnPaint(Forms.PaintEventArgs e) => Forms.TextRenderer.DrawText(e.Graphics, Text, Font,
            ClientRectangle, ForeColor, Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.NoPadding |
            Forms.TextFormatFlags.NoPrefix | Forms.TextFormatFlags.SingleLine | Forms.TextFormatFlags.EndEllipsis |
            (TextAlign == ContentAlignment.MiddleRight ? Forms.TextFormatFlags.Right : Forms.TextFormatFlags.Left));
    }
}
