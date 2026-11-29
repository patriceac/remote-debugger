using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    internal enum SignInFieldCheck { Match, FocusReturned, Missing, Changed }
    internal enum RestartSignInCheck { Waiting, ManualSignIn, Ready }

    internal string? AttendedRestartTarget { get; init; }
    private Func<string>? restartSignInInstruction;

    private async Task OpenAttendedRestartAsync(string machine)
    {
        try
        {
            var target = client ?? throw new InvalidOperationException(UiText.ConnectBeforeAction);
            var heartbeat = await target.HeartbeatAsync(default);
            if (!string.Equals(heartbeat.Str("machine"), machine, StringComparison.OrdinalIgnoreCase) ||
                !heartbeat.GetProperty("session").GetProperty("connected").GetBoolean())
                throw new InvalidOperationException(UiText.ConnectBeforeAction);
            // Only the current saved, authenticated target participates in this GUI launch.
            if (!heartbeat.GetProperty("binaryMatched").GetBoolean() || !Safety.Equal(heartbeat.Str("agentBinarySha256"), ExecutableIdentity.Sha256))
            {
                using var sync = new CancellationTokenSource(TimeSpan.FromSeconds(SupportOperationTimeouts.ControllerSynchronizationSeconds));
                await SynchronizeClientAsync(target, ++operationGeneration, sync.Token);
            }
            var connection = target.Connection;
            selectedPeer = new(machine, connection.Host, connection.Port, connection.Fingerprint,
                InternetSettings.IsSupportId(connection.Host) ? connection.Host : "");
            selectedFingerprint = connection.Fingerprint;
            host.SetText(connection.Host);
            clientUpToDate = supportSession = heartbeatHealthy = true;
            powerHold ??= PowerHold.Acquire();
            SelectRole(1); SelectControllerPage(1); StartHeartbeat(); RefreshControllerControls();
            await RequestRemotePowerAsync(true, attended: true);
        }
        catch (Exception ex) { Forms.MessageBox.Show(this, ex.Message, "Remote Debugger", Forms.MessageBoxButtons.OK, Forms.MessageBoxIcon.Error); }
    }

    private async Task<(RestartSignInCheck Check, RemoteClient? Probe)> ProbeRestartSignInAsync(
        RemoteClient original, RemoteClient? existing, PowerPreflight before, CancellationToken ct)
    {
        var login = existing ?? new RemoteClient(original.Connection with { Token = "" }) { AdminRoot = root };
        var check = RestartSignInCheck.Waiting;
        bool reuseGrant = false;
        try
        {
            using var probe = CancellationTokenSource.CreateLinkedTokenSource(ct);
            probe.CancelAfter(TimeSpan.FromSeconds(14));
            if (existing == null)
            {
                var settings = InternetSettings.Load(root) ?? throw new InvalidOperationException(UiText.InternetSetupRequired);
                await login.PairAsync(settings.AuthenticationSecret(original.Connection.Host), probe.Token);
            }
            // A paired sign-in worker rejects a second pairing. Retain its grant for the next probe.
            reuseGrant = true;
            var status = RemoteClient.Require(await login.CallAsync("status", ct: probe.Token));
            if (status.TryGetProperty("signedOut", out var signedOut) && signedOut.ValueKind == JsonValueKind.True)
            {
                var now = RemoteClient.Require(await login.CallAsync("power.preflight", ct: probe.Token)).Deserialize<PowerPreflight>(Json.Options);
                check = CheckRestartSignIn(before, now, Safety.Equal(original.Connection.Fingerprint, login.Connection.Fingerprint));
                if (check == RestartSignInCheck.Ready) return (check, login);
            }
            else reuseGrant = false;
        }
        catch (System.Security.Authentication.AuthenticationException) when (!ct.IsCancellationRequested)
        { check = RestartSignInCheck.ManualSignIn; }
        catch (RemoteOperationException ex) when (!ct.IsCancellationRequested && ex.Code == "access_denied")
        { reuseGrant = false; } // The old worker is gone. Pair with the returning worker on the next probe.
        catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or TimeoutException or OperationCanceledException or JsonException or
            System.Net.Sockets.SocketException or System.Net.WebSockets.WebSocketException or RemoteOperationException or System.Net.Http.HttpRequestException)
        { }
        finally
        {
            if (check != RestartSignInCheck.Ready) await login.CloseHeartbeatChannelAsync();
        }

        return (check, check == RestartSignInCheck.Waiting && reuseGrant ? login : null);
    }

    internal static RestartSignInCheck CheckRestartSignIn(PowerPreflight before, PowerPreflight? now, bool sameFingerprint)
    {
        if (!sameFingerprint) return RestartSignInCheck.ManualSignIn;
        if (now == null || !now.SignInScreenAvailable || string.IsNullOrWhiteSpace(now.BootId) || now.BootId == before.BootId ||
            string.IsNullOrWhiteSpace(now.AccountSid) || string.IsNullOrWhiteSpace(now.Machine)) return RestartSignInCheck.Waiting;
        return string.Equals(now.AccountSid, before.AccountSid, StringComparison.OrdinalIgnoreCase) &&
            string.Equals(now.Machine, before.Machine, StringComparison.OrdinalIgnoreCase)
            ? RestartSignInCheck.Ready : RestartSignInCheck.ManualSignIn;
    }

    private async Task AttendSignInAsync(RemoteClient original, RemoteClient login, PowerPreflight before,
        RestartCredential credential, PowerProgressForm progress, CancellationTokenSource lifetime, bool continuous = false)
    {
        var ct = lifetime.Token;

        if (!continuous) await login.PreferDirectAtSessionStartAsync(ct);
        ct.ThrowIfCancellationRequested();
        if (!ReferenceEquals(client, original) || terminating) throw new OperationCanceledException(ct);
        bool pin = credential.SavedPin;
        string ChooseField() => UiText.Format(UiText.Get("AttendedChooseField"), before.Account, UiText.Get(pin ? "AttendedPin" : "AttendedPassword"));
        restartSignInInstruction = ChooseField;
        if (!continuous) { client = login; sessionGeneration++; }
        selectingSignInField = true; heartbeatHealthy = true;
        SelectControllerPage(1); progress.Hide();
        restartWithApproval.Text = UiText.Cancel; restartWithApproval.Enabled = true;
        _ = StartStreamAsync();
        diagnostics.Record("restart_sign_in_waiting_for_field", DiagnosticContext());
        string candidate = "";
        bool reselect = false;
        void FieldSelected(object? sender, Forms.MouseEventArgs e)
        {
            if (reselect && e.Button == Forms.MouseButtons.Left && CanSendInput() &&
                geometry?.MapLetterbox(screen.Width, screen.Height, e.X, e.Y) != null)
                reselect = false;
        }
        screen.MouseUp += FieldSelected;
        try
        {
            while (true)
            {
                ct.ThrowIfCancellationRequested();
                if (!ReferenceEquals(client, login) || terminating) { lifetime.Cancel(); ct.ThrowIfCancellationRequested(); }
                string field;
                try { field = await ReadSignInFieldAsync(login, ct); }
                catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or RemoteOperationException or System.Net.Sockets.SocketException)
                { break; } // The user may have signed in directly in the viewer.
                if (!continuous && liveStream != null && login.ScreenRoute == "Relay" && RemoteClient.IsLanAddress(login.Connection.DirectHost))
                {
                    StopStream(() => UiText.ReconnectingStream);
                    await login.CloseInputChannelAsync();
                    ct.ThrowIfCancellationRequested();
                    _ = StartStreamAsync();
                }
                if (reselect || !liveFrameFresh || !PairingExchange.ValidHash(field) || !Safety.Equal(candidate, field))
                {
                    candidate = liveFrameFresh && !reselect ? field : "";
                    await Task.Delay(500, ct);
                    continue;
                }
                candidate = "";
                restartSignInInstruction = ChooseField; RefreshFooter();
                diagnostics.Record("restart_sign_in_approval_requested", DiagnosticContext());
                using var approval = new RestartSignInForm(before.Machine, true, pin);
                using var close = ct.Register(() => { if (approval.IsHandleCreated && !approval.IsDisposed) approval.BeginInvoke(approval.Close); });
                if (approval.ShowDialog(this) != Forms.DialogResult.OK) { lifetime.Cancel(); ct.ThrowIfCancellationRequested(); }
                string prompt = UiText.Format(UiText.Get("AttendedUnlockTitle"), before.Machine) + " · " + before.Account;
                string? rejected = null;
                bool signInScreenUnavailable = false;
                bool verified = await credential.UseAfterVerificationAsync(Handle, prompt, async (bytes, savedPin) =>
                {
                    ct.ThrowIfCancellationRequested();
                    if (savedPin != pin) { rejected = "sign_in_method_changed"; return; }
                    SignInFieldCheck check;
                    try { check = await RecheckSignInFieldAsync(field, () => ReadSignInFieldAsync(login, ct), ct); }
                    catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or System.Net.Sockets.SocketException or
                        System.Net.WebSockets.WebSocketException or System.Net.Http.HttpRequestException or RemoteOperationException or OperationCanceledException)
                    {
                        signInScreenUnavailable = true;
                        diagnostics.Record("restart_sign_in_recheck", DiagnosticContext(), "sign_in_screen_unavailable", ex);
                        return;
                    }
                    if (!ReferenceEquals(client, login) || terminating) { rejected = "sign_in_session_changed"; return; }
                    if (check is not (SignInFieldCheck.Match or SignInFieldCheck.FocusReturned))
                    {
                        rejected = check == SignInFieldCheck.Missing ? "sign_in_field_unfocused" : "sign_in_field_changed";
                        return;
                    }
                    if (check == SignInFieldCheck.FocusReturned)
                        diagnostics.Record("restart_sign_in_recheck", DiagnosticContext(), "sign_in_field_returned");
                    ct.ThrowIfCancellationRequested();
                    // This is one operator-approved use of the existing viewer channel, never a queued or retried input.
                    var input = RemoteClient.Require(await login.SendInputAsync(new { kind = "text", text = Encoding.UTF8.GetString(bytes.Span), focusedPasswordField = field }, ct));
                    if (input.ValueKind == JsonValueKind.Object && input.TryGetProperty("applied", out var applied) && applied.ValueKind == JsonValueKind.True)
                        diagnostics.Record("restart_sign_in_input_applied", DiagnosticContext(), savedPin ? "saved_pin" : "saved_password");
                    await Task.Delay(450, ct);
                    // A PIN can complete sign-in as soon as Windows receives its last character.
                    string remainingField;
                    try { remainingField = await ReadSignInFieldAsync(login, ct); }
                    catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or System.Net.Sockets.SocketException or RemoteOperationException or OperationCanceledException)
                    { return; }
                    if (remainingField == field)
                    {
                        RemoteClient.Require(await login.SendInputAsync(new { kind = "keyDown", virtualKey = 13, focusedPasswordField = field }, ct));
                        RemoteClient.Require(await login.SendInputAsync(new { kind = "keyUp", virtualKey = 13 }, ct));
                    }
                }, ct);
                if (!verified) { lifetime.Cancel(); ct.ThrowIfCancellationRequested(); }
                if (signInScreenUnavailable) break;
                if (rejected != null)
                {
                    diagnostics.Record("restart_sign_in_recheck", DiagnosticContext(), rejected);
                    pin = credential.SavedPin;
                    reselect = true;
                    restartSignInInstruction = () => UiText.Get("AttendedReselectField"); RefreshFooter();
                    continue;
                }
                // Keep the viewer available on rejection. Each further attempt requires a new explicit approval.
                for (int i = 0; i < 12; i++)
                {
                    await Task.Delay(500, ct);
                    try { _ = await ReadSignInFieldAsync(login, ct); }
                    catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or RemoteOperationException or System.Net.Sockets.SocketException or OperationCanceledException)
                    { return; }
                }
                using var correction = new RestartSignInForm(before.Machine, false, credential.SavedPin, correcting: true);
                using var stopCorrection = ct.Register(() => { if (correction.IsHandleCreated && !correction.IsDisposed) correction.BeginInvoke(correction.Close); });
                if (correction.ShowDialog(this) != Forms.DialogResult.OK) { lifetime.Cancel(); ct.ThrowIfCancellationRequested(); }
                if (correction.Entered.Length > 0) credential.Save(correction.Entered, correction.IsPin);
                pin = credential.SavedPin;
            }
        }
        finally
        {
            screen.MouseUp -= FieldSelected;
            selectingSignInField = false;
            restartSignInInstruction = null;
            restartWithApproval.Text = UiText.Get("AttendedAction");
            if (!continuous && ReferenceEquals(client, login))
            {
                StopStream(() => UiText.RestoringSupport); InvalidateInputSession();
                heartbeatHealthy = liveFrameFresh = false; sessionGeneration++; client = original;
            }
            if (!continuous)
            {
                await login.CloseInputChannelAsync(); await login.CloseHeartbeatChannelAsync();
                if (!progress.IsDisposed && !ct.IsCancellationRequested) progress.Show(this);
            }
            RefreshFooter(); RefreshPowerControls();
        }
    }

    internal static async Task<SignInFieldCheck> RecheckSignInFieldAsync(string approved, Func<Task<string>> readCurrent, CancellationToken ct)
    {
        // An empty result can be a transient focus lookup. A different field invalidates the approval immediately.
        for (int attempt = 0; attempt < 3; attempt++)
        {
            ct.ThrowIfCancellationRequested();
            string current = await readCurrent();
            if (current.Length != 0)
            {
                if (!Safety.Equal(approved, current)) return SignInFieldCheck.Changed;
                return attempt == 0 ? SignInFieldCheck.Match : SignInFieldCheck.FocusReturned;
            }
            if (attempt < 2) await Task.Delay(250, ct);
        }
        return SignInFieldCheck.Missing;
    }

    private static async Task<string> ReadSignInFieldAsync(RemoteClient login, CancellationToken ct)
    {
        var status = RemoteClient.Require(await login.CallAsync("status", new { focusedPasswordField = true }, ct, seconds: 5));
        if (!status.GetProperty("signedOut").GetBoolean()) throw new IOException("Windows left the sign-in screen.");
        return status.Str("field");
    }
}
