using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private readonly Forms.Button restartRemote = RailSubButton(() => UiText.RestartRemotePc, "restartRemotePc");
    private readonly Forms.Button restartWithApproval = RailSubButton(() => UiText.Get("AttendedAction"), "restartWithApproval");
    private bool selectingSignInField;
    private TaskCompletionSource? restartDesktopFrame;
    private readonly Forms.Button shutdownRemote = RailSubButton(() => UiText.ShutdownRemotePc, "shutdownRemotePc");
    private CancellationTokenSource? powerLifetime;
    private bool powerBusy;

    private void InitializePowerControls(Forms.Control container)
    {
        container.Controls.Add(restartRemote); container.Controls.Add(restartWithApproval); container.Controls.Add(shutdownRemote);
        restartWithApproval.Click += async (_, _) =>
        {
            if (selectingSignInField) powerLifetime?.Cancel();
            else await RequestRemotePowerAsync(true, attended: true);
        };
        restartRemote.Click += async (_, _) => await RequestRemotePowerAsync(true);
        shutdownRemote.Click += async (_, _) => await RequestRemotePowerAsync(false);
    }

    private void RefreshPowerControls()
    {
        restartRemote.Visible = shutdownRemote.Visible = rolePages.SelectedIndex == 1 && supportSession;
        restartWithApproval.Visible = restartRemote.Visible && PrivateInternet;
        restartWithApproval.Enabled = restartRemote.Enabled = shutdownRemote.Enabled = supportSession && heartbeatHealthy && !powerBusy && !clientUpdateBusy &&
            !pairingBusy && !terminating && action == null && fileTransferLifetime == null;
        if (selectingSignInField) restartWithApproval.Enabled = true;
    }

    private async Task RequestRemotePowerAsync(bool restart, bool attended = false)
    {
        if (!restartRemote.Enabled || client is not { } target) return;
        powerBusy = true; RefreshControllerControls();
        using var lifetime = new CancellationTokenSource(); powerLifetime = lifetime;
        var priorLan = RemoteClient.IsLanAddress(target.Connection.DirectHost)
            ? new DirectEndpoint(target.Connection.DirectHost, target.Connection.DirectPort) : null;
        string id = Guid.NewGuid().ToString("N"), password = "";
        RemoteClient? signInClient = null, signInProbe = null;
        bool requested = false, paused = false, restored = false, once = false, automatic = false;
        PowerProgressForm? progress = null;
        try
        {
            var preflight = RemoteClient.Require(await target.CallAsync("power.preflight", ct: lifetime.Token, seconds: 30))
                .Deserialize<PowerPreflight>(Json.Options) ?? throw new InvalidDataException("Missing restart preflight.");
            automatic = preflight.ExpectedReturn == "existing_automatic_desktop";
            string expectation;
            RestartCredential? credential = null;
            if (attended)
            {
                if (!preflight.SignInScreenAvailable || string.IsNullOrEmpty(preflight.BootId) ||
                    !InternetSettings.IsSupportId(target.Connection.Host))
                    throw new InvalidOperationException(UiText.Get("AttendedUnavailable"));
                credential = new RestartCredential(root, target.Connection.Fingerprint, preflight.AccountSid);
                using var entry = new RestartSignInForm(preflight.Machine, credential.SavedPin);
                if (entry.ShowDialog(this) != Forms.DialogResult.OK) return;
                if (entry.Entered.Length > 0) credential.Save(entry.Entered, entry.IsPin);
                else if (credential.SavedPin != entry.IsPin) credential = null;
                expectation = UiText.Get("AttendedWaiting");
            }
            else using (var options = new PowerConfirmationForm(preflight, restart))
            {
                if (options.ShowDialog(this) != Forms.DialogResult.OK) return;
                once = options.OneTimeLogin;
                password = options.Password;
                if (once)
                {
                    _ = RemoteClient.Require(await target.CallAsync("power.validateLogin", new { password }, lifetime.Token, seconds: 30));
                    automatic = true;
                }
                expectation = UiText.Get(automatic ? "PowerAutomaticReturn" : "PowerManualReturn");
            }
            progress = new PowerProgressForm(restart, restart ? expectation : preflight.Machine + " · " + UiText.ShutdownRemotePc, lifetime.Cancel);
            progress.Show(this); progress.SetStage(0, UiText.PreparingPowerOperation);
            clipboardLifetime?.Cancel(); localClipboard?.Pause(); heartbeatLifetime?.Cancel();
            StopStream(() => UiText.PreparingPowerOperation); inputRecoveryTimer.Stop(); InvalidateInputSession();
            await ReleaseHeldInputAsync(target); await target.CloseHeartbeatChannelAsync();
            if (restart) await target.CloseInputChannelAsync();
            heartbeatHealthy = liveFrameFresh = false; paused = true;
            requested = true;
            var result = RemoteClient.Require(await target.CallAsync("power.issue", new
            {
                operationId = id, action = restart ? "restart" : "shutdown", oneTimeLogin = once, password
            }, lifetime.Token, seconds: 30));
            password = "";
            var issued = result.GetProperty("issued");
            var receivedAt = DateTimeOffset.UtcNow;
            var serverNow = issued.GetProperty("serverUtc").GetDateTimeOffset();
            var countdownEnd = receivedAt + (issued.GetProperty("countdownEndUtc").GetDateTimeOffset() - serverNow);
            progress.SetDeadline(countdownEnd, countdown: true);
            progress.SetStage(1, restart ? UiText.RestartCountdown : UiText.ShutdownCountdown);
            diagnostics.Record(restart ? "restart_accepted" : "shutdown_accepted", DiagnosticContext());
            while (DateTimeOffset.UtcNow < countdownEnd) await Task.Delay(100, lifetime.Token);
            if (!restart)
            {
                ClearPowerControllerSession(target);
                SetFooterMessage(() => UiText.ShutdownAccepted); SetFooterDetail(() => UiText.PowerOffNotConfirmed); RefreshFooter();
                progress.Complete(UiText.PowerOffNotConfirmed);
                return;
            }

            string ticket = result.Str("reconnectTicket");
            var deadline = receivedAt + (result.GetProperty("reconnectExpiresUtc").GetDateTimeOffset() - serverNow);
            progress.SetDeadline(deadline, countdown: false);
            progress.SetStage(2, automatic ? UiText.WaitingForRemotePc : UiText.WaitingForManualSignIn);
            lifetime.CancelAfter(deadline - DateTimeOffset.UtcNow > TimeSpan.Zero ? deadline - DateTimeOffset.UtcNow : TimeSpan.FromMilliseconds(1));
            var signIn = RestartSignInCheck.Waiting;
            while (!lifetime.IsCancellationRequested)
            {
                bool agentReturned = false, continuing = false;
                try
                {
                    var resumed = RemoteClient.Require(await target.CallAsync("power.resume", new { ticket }, lifetime.Token, seconds: 8));
                    agentReturned = true;
                    if (resumed.TryGetProperty("signedOut", out var signedOut) && signedOut.ValueKind == JsonValueKind.True)
                    {
                        continuing = true;
                        await CompleteRestartInViewerAsync(target, priorLan, preflight, credential, progress, lifetime);
                        restored = true;
                        return;
                    }
                    var heartbeat = await target.HeartbeatAsync(lifetime.Token);
                    if (!heartbeat.TryGetProperty("binaryMatched", out var matched) || matched.ValueKind != JsonValueKind.True)
                        throw new InvalidOperationException("The returning agent identity does not match.");
                    var frame = RemoteClient.Require(await target.CallAsync("screenshot", new { monitor = MonitorValue() }, lifetime.Token, seconds: 15))
                        .Deserialize<ScreenFrame>(Json.Options) ?? throw new InvalidDataException("A fresh desktop frame is required.");
                    await target.PreferDirectAtSessionStartAsync(lifetime.Token);
                    RemoteClient.Require(await target.SendInputAsync(new { kind = "release" }, lifetime.Token, seconds: 30));
                    progress.SetStage(4, UiText.RestoringSupport);
                    _ = RemoteClient.Require(await target.CallAsync("power.ready", ct: lifetime.Token, seconds: 30));
                    if (!ReferenceEquals(client, target)) return;
                    Present(frame); inputState.Released(); heartbeatHealthy = true; clientUpToDate = true;
                    restored = true; powerBusy = false; StartHeartbeat(); _ = StartStreamAsync();
                    progress.Complete(UiText.DesktopReady);
                    diagnostics.Record("restart_desktop_ready", DiagnosticContext());
                    SetFooterMessage(() => UiText.DesktopReady); RefreshFooter();
                    return;
                }
                catch (OperationCanceledException) when (lifetime.IsCancellationRequested) { throw; }
                catch (Exception) when (!continuing)
                {
                    await target.CloseHeartbeatChannelAsync();
                    if (credential != null && !agentReturned && signIn == RestartSignInCheck.Waiting)
                    {
                        (signIn, signInProbe) = await ProbeRestartSignInAsync(target, signInProbe, preflight, lifetime.Token);
                        if (signIn == RestartSignInCheck.Ready && signInProbe != null)
                        {
                            signInClient = signInProbe;
                            progress.SetStage(3, UiText.Get("AttendedScreenReady"));
                            await AttendSignInAsync(target, signInClient, preflight, credential, progress, lifetime);
                        }
                        else if (signIn == RestartSignInCheck.ManualSignIn)
                            diagnostics.Record("restart_sign_in_manual", DiagnosticContext(), "sign_in_identity_unverified");
                    }
                    if (signIn == RestartSignInCheck.ManualSignIn)
                        progress.SetStage(3, UiText.Get("RestartSignInManually"));
                    else if (agentReturned)
                        progress.SetStage(3, UiText.WindowsNeedsSignInOrUnlock);
                    else if (signIn == RestartSignInCheck.Ready)
                        progress.SetStage(4, UiText.RestoringSupport);
                    else
                        progress.SetStage(2, automatic ? UiText.WaitingForRemotePc : UiText.WaitingForManualSignIn);
                    await Task.Delay(2000, lifetime.Token);
                }
            }
        }
        catch (OperationCanceledException) when (lifetime.IsCancellationRequested)
        {
            bool released = signInClient != null && await TryStopRestartWaitAsync(signInClient, id);
            bool cancelled = requested && !released && await TryCancelRemotePowerAsync(target, id);
            if (cancelled && ReferenceEquals(client, target) && !terminating)
            { restored = true; powerBusy = false; StartHeartbeat(); _ = StartStreamAsync(); }
            else if (requested)
            {
                if (!released) released = await TryStopRestartWaitAsync(target, id);
                ClearPowerControllerSession(target);
                connectionState.SetText(() => restart
                    ? released ? UiText.RestartWaitStopped + ". " + UiText.IssuedRestartCannotBeUndone : UiText.Get("RestartReleaseUnconfirmed")
                    : UiText.ShutdownAccepted + " " + UiText.PowerOffNotConfirmed);
            }
            SetFooterMessage(() => cancelled ? UiText.PowerCountdownCancelled : restart ? UiText.RestartWaitStopped : UiText.ShutdownAccepted);
            SetFooterDetail(() => cancelled ? UiText.SessionEstablished : restart ? UiText.IssuedRestartCannotBeUndone : UiText.PowerOffNotConfirmed); RefreshFooter();
        }
        catch (Exception ex)
        {
            bool releaseUnconfirmed = false;
            if (requested)
            {
                bool released = signInClient != null && await TryStopRestartWaitAsync(signInClient, id);
                bool cancelled = !released && await TryCancelRemotePowerAsync(target, id);
                if (!cancelled)
                {
                    releaseUnconfirmed = restart && !released && !await TryStopRestartWaitAsync(target, id);
                    ClearPowerControllerSession(target);
                }
            }
            diagnostics.Record("power_operation_failed", DiagnosticContext(), exception: ex, incident: true);
            Forms.MessageBox.Show(this, releaseUnconfirmed ? ex.Message + Environment.NewLine + UiText.Get("RestartReleaseUnconfirmed") : ex.Message, restart ? UiText.RestartRemotePc : UiText.ShutdownRemotePc,
                Forms.MessageBoxButtons.OK, Forms.MessageBoxIcon.Error);
        }
        finally
        {
            password = ""; powerBusy = false;
            if (ReferenceEquals(powerLifetime, lifetime)) powerLifetime = null;
            if (progress is { Finished: false }) progress.CloseAfterOperation();
            if (paused && !restored && ReferenceEquals(client, target) && supportSession && !terminating)
            { StartHeartbeat(); _ = StartStreamAsync(); }
            RefreshControllerControls(); RefreshClipboardSharing();
        }
    }

    private async Task CompleteRestartInViewerAsync(RemoteClient target, DirectEndpoint? priorLan, PowerPreflight before,
        RestartCredential? credential, PowerProgressForm progress, CancellationTokenSource lifetime)
    {
        var ct = lifetime.Token;
        if (priorLan == null || !await target.TryPreferDirectAsync([priorLan], ct, retryFailedRoutes: true))
            await target.PreferDirectAtSessionStartAsync(ct);
        target.SignInDesktopInput = true;
        var firstDesktopFrame = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        restartDesktopFrame = firstDesktopFrame;
        try
        {
            selectingSignInField = true;
            restartSignInInstruction = () => UiText.WindowsNeedsSignInOrUnlock;
            heartbeatHealthy = true;
            restartWithApproval.Text = UiText.Cancel;
            progress.SetStage(3, UiText.WindowsNeedsSignInOrUnlock);
            progress.Hide();
            StartHeartbeat();
            SelectControllerPage(1);
            _ = StartStreamAsync();
            if (credential != null)
            {
                try
                {
                    var current = RemoteClient.Require(await target.CallAsync("power.preflight", ct: ct, seconds: 8)).Deserialize<PowerPreflight>(Json.Options);
                    if (CheckRestartSignIn(before, current, true) == RestartSignInCheck.Ready)
                        await AttendSignInAsync(target, target, before, credential, progress, lifetime, continuous: true);
                }
                catch (Exception ex) when (!ct.IsCancellationRequested && IsOptionalRestartSignInFailure(ex)) { }
            }
            await firstDesktopFrame.Task.WaitAsync(ct);

            // No input queued on Winlogon may be sent to the new desktop.
            selectingSignInField = false;
            ReleaseHeldInputForCurrentSession();
            target.SignInDesktopInput = false;
            while (true)
            {
                ct.ThrowIfCancellationRequested();
                try
                {
                    RemoteClient.Require(await target.SendInputAsync(new { kind = "release" }, ct, seconds: 10));
                    RemoteClient.Require(await target.CallAsync("power.ready", ct: ct, seconds: 10));
                    break;
                }
                catch (Exception ex) when (!ct.IsCancellationRequested && (ex is IOException or System.Net.Sockets.SocketException or OperationCanceledException ||
                    ex is RemoteOperationException { Code: "sign_in_pending" or "input_blocked" or "cancelled_or_timeout" }))
                {
                    await Task.Delay(500, ct);
                }
            }
            inputState.Released();
            clientUpToDate = true;
            progress.Complete(UiText.DesktopReady);
            progress.CloseAfterOperation();
            diagnostics.Record("restart_desktop_ready", DiagnosticContext());
            SetFooterMessage(() => UiText.DesktopReady); RefreshFooter();
        }
        finally
        {
            restartDesktopFrame = null;
            selectingSignInField = false;
            restartSignInInstruction = null;
            target.SignInDesktopInput = false;
            restartWithApproval.Text = UiText.Get("AttendedAction");
        }
    }

    private static async Task<bool> TryStopRestartWaitAsync(RemoteClient target, string id)
    {
        using var stop = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        try
        {
            var reply = RemoteClient.Require(await target.CallAsync("power.cancelWait", new { operationId = id }, stop.Token, seconds: 4));
            return reply.TryGetProperty("waitingStopped", out var stopped) && stopped.ValueKind == JsonValueKind.True;
        }
        catch (Exception ex) when (ex is IOException or System.Net.Sockets.SocketException or System.Net.WebSockets.WebSocketException or
            System.Net.Http.HttpRequestException or System.Security.Authentication.AuthenticationException or RemoteOperationException or OperationCanceledException)
        { return false; }
    }

    private static async Task<bool> TryCancelRemotePowerAsync(RemoteClient target, string id)
    {
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(6));
        try
        {
            var reply = RemoteClient.Require(await target.CallAsync("power.cancel", new { operationId = id }, timeout.Token, seconds: 5));
            return reply.TryGetProperty("cancelled", out var cancelled) && cancelled.ValueKind == JsonValueKind.True;
        }
        catch { return false; }
    }

    private void ClearPowerControllerSession(RemoteClient target)
    {
        if (!ReferenceEquals(client, target)) return;
        heartbeatLifetime?.Cancel(); clipboardLifetime?.Cancel(); localClipboard?.Pause();
        StopStream(() => UiText.NoActiveConnection); supportSession = heartbeatHealthy = false; sessionGeneration++;
        // Forget this grant locally, even when the target is unreachable. A new support action must pair again.
        try
        {
            if (File.Exists(ConnectionPath))
            {
                var saved = RemoteClient.Load(ConnectionPath).Connection;
                if (Safety.Equal(saved.Fingerprint, target.Connection.Fingerprint) && Safety.Equal(saved.Token, target.Connection.Token))
                    File.Delete(ConnectionPath);
            }
        }
        catch (Exception ex) when (ex is IOException or System.Security.Cryptography.CryptographicException) { }
        ClearControllerSession(); SelectControllerPage(0);
    }
}

internal sealed class PowerConfirmationForm : Forms.Form
{
    private readonly Forms.CheckBox once = new SignInCheckBox { Name = "oneTimeLogin", TabIndex = 0 };
    private readonly Forms.TextBox password = new() { Name = "oneTimePassword", UseSystemPasswordChar = true, MaxLength = 512, BorderStyle = Forms.BorderStyle.None };
    private readonly Forms.Label heading = Copy(), summary = Copy(), countdown = Copy(), unsaved = Copy(), hint = Copy(), account = Copy(), passwordLabel = Copy();
    private readonly Forms.Panel notice = new(), footer = new(), passwordField;
    private readonly Forms.Control glyph;
    private readonly Forms.Button confirm, cancel;
    private readonly bool restart;
    private bool arranging, ready;
    public bool OneTimeLogin => restart && once.Enabled && once.Checked;
    public string Password => OneTimeLogin ? password.Text : "";

    internal PowerConfirmationForm(PowerPreflight preflight, bool restart)
    {
        this.restart = restart;
        SuspendLayout();
        Text = restart ? UiText.RestartRemotePc : UiText.ShutdownRemotePc; Name = restart ? "restartOptions" : "shutdownConfirm";
        StartPosition = Forms.FormStartPosition.CenterParent; FormBorderStyle = Forms.FormBorderStyle.FixedDialog;
        MaximizeBox = MinimizeBox = false; ShowInTaskbar = false;
        AutoScaleDimensions = new(96, 96); AutoScaleMode = Forms.AutoScaleMode.Dpi;
        Font = new("Segoe UI", 12.5f); BackColor = Color.White; ForeColor = Color.FromArgb(9, 18, 38);
        ClientSize = new(restart ? 630 : 570, 390);
        heading.Name = "powerQuestion"; heading.Font = new("Segoe UI", 19.5f, FontStyle.Bold); heading.ForeColor = ForeColor;
        heading.Text = UiText.Format(UiText.Get(restart ? "RestartPcQuestion" : "ShutdownPcQuestion"), preflight.Machine);
        glyph = UiGlyph.Icon(restart ? UiGlyph.Restart : UiGlyph.Wake, 42, restart ? AppTheme.Accent : Color.FromArgb(231, 188, 106));
        countdown.Text = UiText.Get("PowerCountdownNotice"); unsaved.Text = UiText.Get("PowerUnsavedNotice");
        notice.BackColor = Color.FromArgb(248, 253, 253); notice.Controls.AddRange([countdown, unsaved]);
        notice.Paint += (_, e) =>
        {
            e.Graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
            using var path = new System.Drawing.Drawing2D.GraphicsPath();
            int d = Px(10), w = notice.Width - 1, h = notice.Height - 1;
            path.AddArc(0, 0, d, d, 180, 90); path.AddArc(w - d, 0, d, d, 270, 90);
            path.AddArc(w - d, h - d, d, d, 0, 90); path.AddArc(0, h - d, d, d, 90, 90); path.CloseFigure();
            using var pen = new Pen(AppTheme.Line(Color.FromArgb(218, 230, 237))); e.Graphics.DrawPath(pen, path);
        };
        once.Text = UiText.Get("PowerSignInOnce"); once.Enabled = preflight.OneTimeLoginAvailable; once.Visible = restart;
        hint.Text = restart ? preflight.OneTimeLoginAvailable ? UiText.Get("PowerSignInHint") : UiText.OneTimeLoginUnavailable : UiText.Get("PowerReconnectStops");
        hint.Font = new("Segoe UI", restart ? 11.5f : 12.5f);
        account.Name = "oneTimeAccount"; account.Text = preflight.Account;
        passwordLabel.Text = UiText.WindowsPasswordForOneRestart;
        password.AccessibleName = UiText.WindowsPasswordForOneRestart;
        passwordField = ConnectionField.Wrap(password, 42); passwordField.Dock = Forms.DockStyle.None; passwordField.TabIndex = 1;
        confirm = ActionButton(UiText.Get(restart ? "RestartPcAction" : "ShutdownPcAction"), restart ? AppTheme.Accent : Color.FromArgb(184, 61, 73));
        confirm.Name = restart ? "continueRestart" : "confirmShutdown"; confirm.DialogResult = Forms.DialogResult.OK; confirm.TabIndex = 1;
        cancel = ActionButton(UiText.Cancel, Color.FromArgb(237, 242, 245)); cancel.Name = "cancelPower"; cancel.ForeColor = ForeColor;
        cancel.FlatAppearance.BorderSize = 1; cancel.DialogResult = Forms.DialogResult.Cancel; cancel.TabIndex = 0;
        footer.TabIndex = 2; footer.Controls.AddRange([cancel, confirm]);
        footer.Paint += (_, e) => { using var pen = new Pen(AppTheme.Line(Color.FromArgb(218, 230, 237))); e.Graphics.DrawLine(pen, 0, 0, footer.Width, 0); };
        Controls.AddRange([glyph, heading, summary, notice, once, hint, account, passwordLabel, passwordField, footer]);
        void UpdateLogin()
        {
            password.Enabled = account.Visible = passwordLabel.Visible = passwordField.Visible = OneTimeLogin;
            if (!OneTimeLogin) password.Clear();
            summary.Text = UiText.Get(!restart ? "PowerSessionEnds" : OneTimeLogin || preflight.ExpectedReturn == "existing_automatic_desktop" ? "PowerAutomaticReturn" : "PowerManualReturn");
            PerformLayout();
        }
        once.CheckedChanged += (_, _) => { UpdateLogin(); if (OneTimeLogin) password.Focus(); };
        AcceptButton = cancel; CancelButton = cancel; ActiveControl = cancel;
        ready = true; UpdateLogin(); ResumeLayout(true); AppTheme.Apply(this);
    }

    private static Forms.Label Copy() => new() { UseMnemonic = false, ForeColor = Color.FromArgb(74, 93, 107) };
    private static Forms.Button ActionButton(string text, Color color) => new WorkspaceButton
    {
        Text = text, BackColor = color, ForeColor = Color.White, FlatStyle = Forms.FlatStyle.Flat,
        FlatAppearance = { BorderSize = 0, BorderColor = Color.FromArgb(218, 230, 237) }, UseMnemonic = false
    };
    private int Px(int value) => (int)Math.Round(value * DeviceDpi / 96f);
    private int Place(Forms.Label label, int x, int y, int width)
    {
        int height = Forms.TextRenderer.MeasureText(label.Text, label.Font, new(width, 0), Forms.TextFormatFlags.WordBreak | Forms.TextFormatFlags.NoPrefix).Height;
        label.SetBounds(x, y, width, height); return label.Bottom;
    }
    private sealed class SignInCheckBox : Forms.CheckBox
    {
        internal SignInCheckBox() { FlatStyle = Forms.FlatStyle.Flat; SetStyle(Forms.ControlStyles.OptimizedDoubleBuffer, true); }
        protected override void OnPaint(Forms.PaintEventArgs e)
        {
            if (Forms.SystemInformation.HighContrast) { base.OnPaint(e); return; }
            e.Graphics.Clear(BackColor); e.Graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
            int size = (int)Math.Round(24 * DeviceDpi / 96f), top = (Height - size) / 2;
            using var path = new System.Drawing.Drawing2D.GraphicsPath();
            int d = Math.Max(4, size / 3), right = size - 1, bottom = top + size - 1;
            path.AddArc(0, top, d, d, 180, 90); path.AddArc(right - d, top, d, d, 270, 90);
            path.AddArc(right - d, bottom - d, d, d, 0, 90); path.AddArc(0, bottom - d, d, d, 90, 90); path.CloseFigure();
            using var pen = new Pen(Checked ? AppTheme.Accent : AppTheme.Dark ? AppTheme.Muted : Color.FromArgb(103, 124, 137), DeviceDpi / 96f);
            if (Checked)
            {
                using var fill = new SolidBrush(AppTheme.Accent); e.Graphics.FillPath(fill, path);
                using var check = new Pen(Color.White, 2 * DeviceDpi / 96f);
                e.Graphics.DrawLines(check, new PointF[] { new(size * .22f, top + size * .50f), new(size * .43f, top + size * .72f), new(size * .80f, top + size * .28f) });
            }
            e.Graphics.DrawPath(pen, path);
            int indent = (int)Math.Round(44 * DeviceDpi / 96f);
            var text = new Rectangle(indent, 0, Width - indent, Height);
            Forms.TextRenderer.DrawText(e.Graphics, Text, Font, text, Enabled ? ForeColor : AppTheme.Ink(Color.Gray),
                Forms.TextFormatFlags.NoPadding | Forms.TextFormatFlags.NoPrefix | Forms.TextFormatFlags.VerticalCenter);
            if (Focused && ShowFocusCues) Forms.ControlPaint.DrawFocusRectangle(e.Graphics, text, ForeColor, BackColor);
        }
    }
    protected override void OnLayout(Forms.LayoutEventArgs e)
    {
        base.OnLayout(e);
        if (!ready || arranging) return;
        arranging = true;
        try
        {
            int pad = Px(30), width = ClientSize.Width - pad * 2, textLeft = pad + Px(68);
            glyph.SetBounds(pad, Px(47), Px(42), Px(42));
            int y = Place(heading, textLeft, Px(44), width - Px(68));
            y = Place(summary, textLeft, y + Px(8), width - Px(68)) + Px(26);
            int noticeY = Place(countdown, Px(20), Px(16), width - Px(40));
            noticeY = Place(unsaved, Px(20), noticeY + Px(6), width - Px(40));
            notice.SetBounds(pad, y, width, noticeY + Px(16)); y = notice.Bottom + Px(26);
            if (restart)
            {
                once.SetBounds(pad, y, width, Math.Max(Px(26), once.GetPreferredSize(new(width, 0)).Height));
                y = Place(hint, pad + Px(44), once.Bottom + Px(4), width - Px(44));
                if (OneTimeLogin)
                {
                    y = Place(account, pad + Px(44), y + Px(18), width - Px(44));
                    y = Place(passwordLabel, pad + Px(44), y + Px(6), width - Px(44));
                    passwordField.SetBounds(pad + Px(44), y + Px(8), width - Px(44), Px(42)); y = passwordField.Bottom;
                }
            }
            else y = Place(hint, pad, y, width);
            footer.SetBounds(0, y + Px(32), ClientSize.Width, Px(84));
            int buttonWidth = Math.Max(Px(134), Forms.TextRenderer.MeasureText(confirm.Text, confirm.Font).Width + Px(32));
            confirm.SetBounds(ClientSize.Width - pad - buttonWidth, Px(20), buttonWidth, Px(44));
            int cancelWidth = Math.Max(Px(112), Forms.TextRenderer.MeasureText(cancel.Text, cancel.Font).Width + Px(32));
            cancel.SetBounds(confirm.Left - Px(12) - cancelWidth, confirm.Top, cancelWidth, confirm.Height);
            ClientSize = new(ClientSize.Width, footer.Bottom);
        }
        finally { arranging = false; }
    }
    protected override void Dispose(bool disposing) { if (disposing) password.Clear(); base.Dispose(disposing); }
}

internal sealed partial class PowerProgressForm : Forms.Form
{
    private readonly Forms.Label? stages;
    private readonly Forms.Label status = new() { Name = "powerState", AutoSize = true, MaximumSize = new(540, 0) };
    private readonly Forms.Label countdown;
    private readonly Forms.ProgressBar? activity;
    private readonly Forms.Button cancel = new() { Name = "cancelPowerWait", AutoSize = true };
    private readonly Forms.Timer timer = new() { Interval = 250 };
    private readonly DateTimeOffset started = DateTimeOffset.UtcNow;
    private readonly Action cancelOperation;
    private readonly bool restart;
    private DateTimeOffset? deadline;
    private TimeSpan deadlineDuration;
    private bool closingAllowed, powerCountdown;
    public bool Finished { get; private set; }
    internal PowerProgressForm(bool restart, string expectation, Action cancelOperation)
    {
        this.restart = restart; this.cancelOperation = cancelOperation;
        Text = restart ? UiText.RestartRemotePc : UiText.ShutdownRemotePc; Name = "powerProgressWindow";
        StartPosition = Forms.FormStartPosition.CenterParent;
        MaximizeBox = MinimizeBox = false; Font = new("Segoe UI", restart ? 10.5f : 10);
        countdown = restart ? new RestartLabel() : new Forms.Label();
        countdown.Name = "powerCountdown"; countdown.AutoSize = true;
        cancel.Text = UiText.Cancel;
        if (restart) InitializeRestartLayout(expectation);
        else
        {
            ClientSize = new(590, 375); MinimumSize = new(530, 375); Padding = new(20);
            stages = new() { Name = "powerStages", AutoSize = true, MaximumSize = new(540, 0) };
            activity = new() { Name = "powerProgress", Width = 530, Height = 8, Style = Forms.ProgressBarStyle.Marquee };
            var layout = new Forms.FlowLayoutPanel { Dock = Forms.DockStyle.Fill, FlowDirection = Forms.FlowDirection.TopDown, WrapContents = false, AutoScroll = true };
            var note = new Forms.Label { AutoSize = true, MaximumSize = new(540, 0), Text = expectation, Margin = new(0, 0, 0, 16) };
            cancel.Margin = new(0, 15, 0, 0);
            layout.Controls.AddRange([note, stages, activity, status, countdown, cancel]);
            Controls.Add(layout);
            AppTheme.Apply(this);
        }
        cancel.Click += (_, _) => CancelOrClose();
        timer.Tick += (_, _) => RenderCountdown(); timer.Start();
        FormClosing += (_, e) => { if (!closingAllowed && !Finished) { e.Cancel = true; CancelOrClose(); } };
    }
    private void CancelOrClose()
    {
        if (Finished) CloseAfterOperation();
        else if (cancel.Enabled) { cancel.Enabled = false; cancelOperation(); }
    }
    internal void SetDeadline(DateTimeOffset value, bool countdown)
    {
        deadline = value; deadlineDuration = value - DateTimeOffset.UtcNow; powerCountdown = countdown;
        cancel.Text = countdown ? UiText.Cancel : UiText.CancelReconnectWait;
        if (restart) FitRestartButton();
        RenderCountdown();
    }
    internal void SetStage(int stage, string message)
    {
        if (restart) { RenderRestartStage(stage, message); return; }
        string[] steps = [UiText.PreparingPowerOperation, UiText.ShutdownCountdown];
        stages!.Text = string.Join("\n", steps.Select((label, index) => (index < stage ? "✓  " : index == stage ? "›  " : "    ") + label));
        status.Text = message;
    }
    private void RenderCountdown()
    {
        var remaining = deadline is { } value ? value - DateTimeOffset.UtcNow : TimeSpan.Zero;
        if (remaining < TimeSpan.Zero) remaining = TimeSpan.Zero;
        if (restart) { RenderRestartClock(remaining); return; }
        countdown.Text = deadline == null ? UiText.Format(UiText.PowerElapsed, DateTimeOffset.UtcNow - started) :
            UiText.Format(powerCountdown ? UiText.PowerCountdownRemaining : UiText.ReconnectTimeRemaining, remaining);
    }
    internal void Complete(string message)
    {
        Finished = true; timer.Stop();
        if (restart) SetStage(6, message);
        else { activity!.Style = Forms.ProgressBarStyle.Continuous; activity.Value = 100; status.Text = message; }
        countdown.Text = ""; cancel.Text = UiText.Close; cancel.Enabled = true;
        if (restart) FitRestartButton();
    }
    internal void CloseAfterOperation() { closingAllowed = true; Close(); }
    protected override void Dispose(bool disposing) { if (disposing) timer.Dispose(); base.Dispose(disposing); }
}
