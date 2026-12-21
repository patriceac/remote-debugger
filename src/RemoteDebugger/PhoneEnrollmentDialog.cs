using System.Drawing.Drawing2D;
using System.Net;
using System.Net.Http;
using System.Runtime.InteropServices;
using QRCoder;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal sealed class PhoneEnrollmentDialog : Forms.Form
{
    private readonly PhoneEnrollmentClient client;
    private readonly Forms.Timer timer = new() { Interval = 500 };
    private CancellationTokenSource? operation;
    private string? secret;
    private PhoneEnrollmentClient.Invitation? invitation;
    private PhoneEnrollmentClient.Match? match;
    private Forms.CheckBox? controller;
    private int FooterY => match?.ControllerPairing == true ? 798 : 687;
    private bool installer, polling, claiming, approving;
    private long nextPoll;
    private static long Now => DateTimeOffset.UtcNow.ToUnixTimeSeconds();
    internal string? ApprovedName { get; private set; }

    internal PhoneEnrollmentDialog(Forms.Form owner, InternetSettings relay, string root)
    {
        client = new(root, relay);
        Name = "phoneEnrollment";
        FormBorderStyle = Forms.FormBorderStyle.None;
        StartPosition = Forms.FormStartPosition.CenterParent;
        ShowInTaskbar = false;
        AutoScaleMode = Forms.AutoScaleMode.None;
        DoubleBuffered = true;
        BackColor = AppTheme.Dark ? Color.FromArgb(34, 34, 34) : Color.White;
        ForeColor = AppTheme.Dark ? Color.FromArgb(250, 250, 250) : Color.FromArgb(23, 40, 51);
        var area = Forms.Screen.FromControl(owner).WorkingArea;
        scale = Math.Min(owner.DeviceDpi / 144f, Math.Min((area.Width - 24) / 848f, (area.Height - 24) / 961f));
        Size rounded = Size.Empty;
        SizeChanged += (_, _) => ControlRegions.ApplyRounded(this, ref rounded, P(17));
        ClientSize = new(P(848), P(834));
        timer.Tick += async (_, _) => await TickAsync();
        Shown += async (_, _) => await StartAsync(false);
    }

    private void EndAttempt()
    {
        timer.Stop();
        operation?.Cancel();
        operation?.Dispose();
        operation = null;
        if (secret != null && ApprovedName == null && !approving) _ = client.CancelAsync(secret);
        secret = null;
    }

    protected override void OnFormClosing(Forms.FormClosingEventArgs e)
    {
        if (approving && e.CloseReason == Forms.CloseReason.UserClosing) e.Cancel = true;
        else EndAttempt();
        base.OnFormClosing(e);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) { EndAttempt(); timer.Dispose(); }
        base.Dispose(disposing);
    }

    private async Task StartAsync(bool shareInstaller)
    {
        EndAttempt();
        operation = new();
        var ct = operation.Token;
        installer = shareInstaller;
        polling = claiming = false;
        match = null;
        invitation = null;
        secret = installer ? null : PhoneEnrollmentClient.NewSecret();
        BuildPage();
        submit.Enabled = false;
        countdown.Text = UiText.Get("Loading");
        try
        {
            var result = installer ? await client.InstallerAsync(ct) : await client.InviteAsync(secret!, ct);
            if (ct.IsCancellationRequested) return;
            invitation = result;
            qr.Image = DrawQr(result.Payload, qr.Width);
            submit.Enabled = true;
            nextPoll = Environment.TickCount64 + 1800;
            timer.Start();
            await TickAsync();
        }
        catch (Exception) when (ct.IsCancellationRequested) { }
        catch (Exception)
        {
            DisableQr();
            error.Text = UiText.Get("PhoneRequestFailed");
            submit.Enabled = !installer;
        }
    }

    private async Task TickAsync()
    {
        if (match != null)
        {
            if (!approving && match.ExpiresUnix <= Now) ExpireMatch();
            return;
        }
        if (invitation == null) return;
        long remaining = invitation.ExpiresUnix - Now;
        if (remaining > 0) countdown.SetText(UiText.Format(UiText.Get("PhoneExpires"), $"{remaining / 60}:{remaining % 60:00}"));
        else if (!polling && !claiming) DisableQr();
        if (installer || polling || claiming || (remaining > 0 && Environment.TickCount64 < nextPoll)) return;
        // A scan just before expiry can still be awaiting confirmation.
        var ct = operation!.Token;
        polling = true;
        try
        {
            var candidate = await client.PollAsync(secret!, ct);
            if (!ct.IsCancellationRequested && match == null && !claiming && candidate != null) ShowMatch(candidate);
        }
        catch (Exception) when (ct.IsCancellationRequested || match != null || claiming) { }
        catch (HttpRequestException ex) when (Expired(ex)) { DisableQr(); }
        catch (Exception) { DisableQr(); error.Text = UiText.Get("PhoneRequestFailed"); }
        finally
        {
            if (!ct.IsCancellationRequested) { polling = false; nextPoll = Environment.TickCount64 + 1800; }
        }
    }

    private void DisableQr()
    {
        timer.Stop();
        qr.Visible = false;
        countdown.Text = UiText.Get("PhoneQrExpired");
        renew.Visible = true;
        if (installer) submit.Enabled = false;
    }

    private async Task ClaimAsync()
    {
        if (claiming || secret == null || match != null) return;
        error.Text = "";
        if (!code.MaskCompleted) { error.Text = UiText.Get("PhoneInvalidCode"); code.Focus(); return; }
        var ct = operation!.Token;
        claiming = true;
        submit.Enabled = false;
        try
        {
            await client.ClaimAsync(secret, code.Text, ct);
            var candidate = await client.PollAsync(secret, ct) ?? throw new InvalidDataException();
            if (!ct.IsCancellationRequested) ShowMatch(candidate);
        }
        catch (Exception) when (ct.IsCancellationRequested) { }
        catch (Exception ex)
        {
            error.Text = UiText.Get(ex is HttpRequestException http && Expired(http) ? "PhoneInvalidCode" : "PhoneRequestFailed");
            code.SelectAll();
            code.Focus();
        }
        finally { if (!ct.IsCancellationRequested) { claiming = false; if (match == null) submit.Enabled = true; } }
    }

    private static bool Expired(HttpRequestException ex) =>
        ex.StatusCode is HttpStatusCode.NotFound or HttpStatusCode.Gone or HttpStatusCode.Conflict;

    private void ShowMatch(PhoneEnrollmentClient.Match candidate)
    {
        match = candidate;
        BuildPage();
        if (candidate.ExpiresUnix <= Now) ExpireMatch();
        else timer.Start();
    }

    private void ExpireMatch()
    {
        timer.Stop();
        error.Text = UiText.Get("PhoneExpired");
        submit.Enabled = false;
        if (controller != null) { controller.Checked = false; controller.Enabled = false; }
    }

    private async Task ApproveAsync()
    {
        if (match == null || secret == null || approving) return;
        if (match.ExpiresUnix <= Now) { ExpireMatch(); return; }
        var ct = operation!.Token;
        approving = true;
        submit.Enabled = false;
        if (controller != null) controller.Enabled = false;
        try
        {
            await client.ApproveAsync(secret, match, controller?.Checked == true, ct);
            if (ct.IsCancellationRequested) return;
            ApprovedName = match.Name;
            approving = false;
            DialogResult = Forms.DialogResult.OK;
        }
        catch (Exception) when (ct.IsCancellationRequested) { }
        catch (HttpRequestException ex) when (Expired(ex)) { ExpireMatch(); }
        catch (Exception)
        {
            error.Text = UiText.Get("PhoneRequestFailed");
            if (controller != null) { controller.Checked = false; controller.Enabled = true; }
            submit.Enabled = true;
        }
        finally { approving = false; }
    }

    private void CopyLink()
    {
        if (!installer || invitation == null || invitation.ExpiresUnix <= Now) { DisableQr(); return; }
        try { Forms.Clipboard.SetText(invitation.Payload); error.Text = ""; submit.Text = UiText.Get("PhoneCopied"); }
        catch (ExternalException) { error.Text = UiText.Get("PhoneRequestFailed"); }
    }

    private static Bitmap DrawQr(string payload, int size)
    {
        using var qr = QRCodeGenerator.GenerateQrCode(payload, QRCodeGenerator.ECCLevel.M);
        var image = new Bitmap(size, size);
        using var graphics = Graphics.FromImage(image);
        graphics.Clear(Color.White);
        int n = qr.ModuleMatrix.Count;
        int Edge(int i) => i * size / n;
        for (int y = 0; y < n; y++)
            for (int x = 0; x < n; x++)
                if (qr.ModuleMatrix[y][x])
                    graphics.FillRectangle(Brushes.Black, Edge(x), Edge(y), Edge(x + 1) - Edge(x), Edge(y + 1) - Edge(y));
        return image;
    }

    private readonly float scale;
    private int P(int n) => (int)Math.Round(n * scale);
    private Color Muted => AppTheme.Dark ? Color.FromArgb(190, 190, 190) : Color.FromArgb(85, 100, 115);
    private Color Line => AppTheme.Dark ? Color.FromArgb(90, 90, 90) : Color.FromArgb(195, 205, 215);
    private Forms.PictureBox qr = null!;
    private Forms.MaskedTextBox code = null!;
    private WorkspaceButton renew = null!, submit = null!;
    private WorkspaceLabel countdown = null!, error = null!;

    private T Place<T>(T control, int x, int y, int w, int h) where T : Forms.Control
    {
        control.SetBounds(P(x), P(y), P(w), P(h));
        Controls.Add(control);
        return control;
    }

    private Font Fit(string text, int px, int width, bool bold = false)
    {
        int size = P(px);
        var style = bold ? FontStyle.Bold : FontStyle.Regular;
        var font = new Font("Segoe UI", size, style, GraphicsUnit.Pixel);
        while (size > P(px * 7 / 10) && Forms.TextRenderer.MeasureText(text, font, Size.Empty,
            Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix).Width > P(width))
        {
            font.Dispose();
            font = new Font("Segoe UI", --size, style, GraphicsUnit.Pixel);
        }
        return font;
    }

    private WorkspaceLabel Label(string text, int x, int y, int w, int h, int px, bool bold = false,
        bool muted = false, bool center = false, bool wrap = false) => Place(new WorkspaceLabel
    {
        Text = text, Font = Fit(text, px, wrap ? w * 3 : w, bold), ForeColor = muted ? Muted : ForeColor,
        TextAlign = center ? ContentAlignment.MiddleCenter : ContentAlignment.MiddleLeft, WrapText = wrap, AutoEllipsis = !wrap
    }, x, y, w, h);

    private WorkspaceButton Button(string key, int x, int y, int w, bool primary = false, string glyph = "") =>
        Place(new WorkspaceButton
        {
            Name = key, Text = UiText.Get(key), UseMnemonic = false, Glyph = glyph,
            Font = Fit(UiText.Get(key), 32, w - (glyph.Length == 0 ? 34 : 87)),
            FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderColor = Muted, BorderSize = primary ? 0 : 1 },
            ForeColor = primary ? Color.White : ForeColor, BackColor = primary ? Color.FromArgb(0, 159, 173) : BackColor
        }, x, y, w, 74);

    private void Symbol(string glyph, int x, int y, int size, bool muted = false) =>
        Place(UiGlyph.Icon(glyph, P(size), muted ? Muted : ForeColor), x, y, size, size);

    private void BuildPage()
    {
        SuspendLayout();
        AcceptButton = CancelButton = null;
        while (Controls.Count > 0) Controls[0].Dispose();
        controller = null;
        int height = P(match?.ControllerPairing == true ? 961 : 834);
        if (Height != height)
        {
            var area = Forms.Screen.FromControl(this).WorkingArea;
            int top = Math.Clamp(Top + (Height - height) / 2, area.Top, Math.Max(area.Top, area.Bottom - height));
            SetBounds(Left, top, Width, height);
        }
        Text = UiText.Get(match != null ? "PhoneConfirm" : installer ? "PhoneShareInstaller" : "PhoneAdd");
        Symbol(match != null ? UiGlyph.Verified : installer ? UiGlyph.Download : UiGlyph.AddPhone, 40, 32, 70);
        Label(Text, 140, 27, 619, 80, 48, bold: true);
        var close = Place(new WorkspaceButton
        {
            Name = "closeEnrollment", AccessibleName = UiText.Get("Close"), TabStop = false,
            Glyph = UiGlyph.Close, FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderSize = 0 },
            BackColor = BackColor, ForeColor = ForeColor, DialogResult = Forms.DialogResult.Cancel
        }, 770, 28, 54, 54);
        CancelButton = close;
        if (match != null) BuildConfirmation(match);
        else
        {
            int side = installer ? 326 : 288, x = installer ? 261 : 56;
            qr = Place(new Forms.PictureBox { AccessibleName = UiText.Get(installer ? "PhoneShareInstaller" : "PhoneScan") }, x, 261, side, side);
            qr.Disposed += (_, _) => qr.Image?.Dispose();
            renew = Button("PhoneRefreshQr", x, 363, side);
            renew.Visible = false;
            renew.Click += async (_, _) => await StartAsync(installer);
            Symbol(UiGlyph.Clock, installer ? 282 : 76, installer ? 595 : 579, 41, true);
            countdown = Label("", installer ? 337 : 140, installer ? 588 : 573, 245, 53, 28, muted: true);
            if (installer) BuildInstaller();
            else BuildEntry();
        }
        error.ForeColor = AppTheme.Dark ? Color.FromArgb(255, 164, 155) : Color.Firebrick;
        ResumeLayout();
        Invalidate();
    }

    private void BuildEntry()
    {
        Label(UiText.Get("PhoneScan"), 44, 161, 331, 68, 40, bold: true);
        Label(UiText.Get("PhoneEnter"), 434, 161, 387, 68, 40, bold: true);
        Label(UiText.Get("PhoneEnterHint"), 437, 239, 378, 97, 30, muted: true, wrap: true);
        code = new Forms.MaskedTextBox("000 000")
        {
            AccessibleName = UiText.SixDigitCode, Name = "phoneCode", AsciiOnly = true, PromptChar = ' ',
            BorderStyle = Forms.BorderStyle.None, Font = Fit("482 917", 46, 300),
            ForeColor = ForeColor, TextMaskFormat = Forms.MaskFormat.ExcludePromptAndLiterals
        };
        var field = ConnectionField.Wrap(code, P(86), BackColor);
        field.Dock = Forms.DockStyle.None;
        Place(field, 437, 369, 373, 86);
        submit = Button("Continue", 437, 493, 373, true, UiGlyph.Arrow);
        submit.Click += async (_, _) => await ClaimAsync();
        AcceptButton = submit;
        error = Label("", 437, 570, 373, 102, 25, wrap: true);
        Symbol(UiGlyph.Download, 41, 731, 48);
        Label(UiText.Get("PhoneNeedApp"), 111, 720, 367, 74, 32);
        Button("PhoneShareInstaller", 495, 721, 326, glyph: UiGlyph.Share).Click += async (_, _) => await StartAsync(true);
        ActiveControl = code;
    }

    private void BuildInstaller()
    {
        Label(UiText.Get("PhoneInstallerTitle"), 25, 143, 798, 62, 39, true, center: true);
        Label(UiText.Get("PhoneInstallerHint"), 26, 201, 796, 50, 29, center: true);
        error = Label("", 22, 634, 804, 48, 25, center: true);
        Label(UiText.Get("PhoneDownloadOnly"), 30, 714, 349, 87, 28, muted: true, wrap: true);
        Button("PhoneBack", 396, 721, 146).Click += async (_, _) => await StartAsync(false);
        submit = Button("PhoneCopyLink", 563, 721, 258, true);
        submit.Click += (_, _) => CopyLink();
    }

    private void BuildConfirmation(PhoneEnrollmentClient.Match candidate)
    {
        Symbol(UiGlyph.Phone, 181, 176, 111);
        Label(candidate.Name, 313, 169, 501, 74, 48, bold: true);
        var role = Label(UiText.Get("PhoneReceiveOnly"), 316, 237, 498, 54, 32, muted: true);
        Label(UiText.Get("PhoneCheckDigits"), 28, 320, 792, 74, 32, center: true);
        Label(candidate.Digits, 17, 368, 814, 192, 139, true, center: true);
        string notice = UiText.Get("PhoneNoSharing");
        var note = Label(notice, 220, 550, 595, 77, 30, muted: true);
        note.Left = (ClientSize.Width - note.GetPreferredSize(Size.Empty).Width + P(54)) / 2;
        Symbol(UiGlyph.Lock, (int)Math.Round(note.Left / scale) - 66, 565, 44, true);
        if (candidate.ControllerPairing)
        {
            string title = UiText.Get("PhoneAllowControl");
            var option = Place(new ControllerOption(this)
            {
                Name = "phoneController", Text = title, AccessibleDescription = UiText.Get("PhoneReplacesController"),
                Font = Fit(title, 31, 590), FlatStyle = Forms.FlatStyle.Flat, Cursor = Forms.Cursors.Hand
            }, 118, 647, 655, 86);
            option.CheckedChanged += (_, _) => role.Text = UiText.Get(option.Checked ? "PhoneController" : "PhoneReceiveOnly");
            controller = option;
        }
        int extra = candidate.ControllerPairing ? 115 : 0;
        error = Label("", 23, 619 + extra, 802, 58, 25, center: true);
        var cancel = Button("Cancel", 297, 721 + extra, 184);
        cancel.DialogResult = Forms.DialogResult.Cancel;
        submit = Button("PhoneConfirm", 505, 721 + extra, 318, true);
        submit.Click += async (_, _) => await ApproveAsync();
        // Pressing Enter to submit a six-digit code must never also grant access.
        ActiveControl = cancel;
    }

    private sealed class ControllerOption(PhoneEnrollmentDialog dialog) : Forms.CheckBox
    {
        protected override void OnPaint(Forms.PaintEventArgs e)
        {
            var g = e.Graphics;
            g.Clear(BackColor);
            g.SmoothingMode = SmoothingMode.AntiAlias;
            float s = dialog.scale;
            using var box = ControlRegions.RoundedPath(new(s, 25 * s, 36 * s, 36 * s), 5 * s);
            using var pen = new Pen(Checked ? AppTheme.Accent : dialog.Muted, Math.Max(1f, 2.3f * s));
            if (Checked)
            {
                using var fill = new SolidBrush(AppTheme.Accent);
                g.FillPath(fill, box);
                using var tick = new Pen(Color.White, 3 * s);
                g.DrawLines(tick, new PointF[] { new(9 * s, 43 * s), new(16 * s, 50 * s), new(29 * s, 36 * s) });
            }
            g.DrawPath(pen, box);
            const Forms.TextFormatFlags flags = Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix |
                Forms.TextFormatFlags.SingleLine | Forms.TextFormatFlags.VerticalCenter;
            var line = new Rectangle(dialog.P(62), dialog.P(2), dialog.P(590), dialog.P(44));
            Forms.TextRenderer.DrawText(g, Text, Font, line, Enabled ? ForeColor : dialog.Muted, flags);
            using var detail = dialog.Fit(AccessibleDescription!, 25, 590);
            line.Y = dialog.P(38);
            Forms.TextRenderer.DrawText(g, AccessibleDescription, detail, line, dialog.Muted, flags);
            if (Focused && ShowFocusCues) Forms.ControlPaint.DrawFocusRectangle(g, ClientRectangle, ForeColor, BackColor);
        }
    }

    protected override void OnPaint(Forms.PaintEventArgs e)
    {
        base.OnPaint(e);
        var g = e.Graphics;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        using var pen = new Pen(Line, Math.Max(1f, 1.6f * scale));
        using var outline = ControlRegions.RoundedPath(new(.8f, .8f, Width - 1.6f, Height - 1.6f), P(17));
        g.DrawPath(pen, outline);
        g.DrawLine(pen, P(28), P(135), P(818), P(135));
        g.DrawLine(pen, P(26), P(FooterY), P(821), P(FooterY));
        if (match == null && !installer) g.DrawLine(pen, P(392), P(167), P(392), P(657));
    }
}
