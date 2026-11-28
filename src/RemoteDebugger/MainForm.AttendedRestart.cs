using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    internal string? AttendedRestartTarget { get; init; }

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
            clientUpToDate = supportSession = heartbeatHealthy = true;
            powerHold ??= PowerHold.Acquire();
            SelectRole(1); SelectControllerPage(1); StartHeartbeat(); RefreshControllerControls();
            await RequestRemotePowerAsync(true, attended: true);
        }
        catch (Exception ex) { Forms.MessageBox.Show(this, ex.Message, "Remote Debugger", Forms.MessageBoxButtons.OK, Forms.MessageBoxIcon.Error); }
    }

    private async Task<bool> TryAttendSignInAsync(RemoteClient original, PowerPreflight before,
        RestartCredential credential, PowerProgressForm progress, CancellationTokenSource lifetime, Action<RemoteClient> rememberSignInClient)
    {
        var ct = lifetime.Token;
        var login = new RemoteClient(original.Connection with { Token = "" }) { AdminRoot = root };
        try
        {
            using var probe = CancellationTokenSource.CreateLinkedTokenSource(ct);
            probe.CancelAfter(TimeSpan.FromSeconds(14));
            var settings = InternetSettings.Load(root) ?? throw new InvalidOperationException(UiText.InternetSetupRequired);
            await login.PairAsync(settings.AuthenticationSecret(original.Connection.Host), probe.Token);
            var status = RemoteClient.Require(await login.CallAsync("status", ct: probe.Token));
            if (!status.GetProperty("signedOut").GetBoolean()) { await login.CloseHeartbeatChannelAsync(); return false; }
            var now = RemoteClient.Require(await login.CallAsync("power.preflight", ct: probe.Token)).Deserialize<PowerPreflight>(Json.Options);
            if (now == null || !now.SignInScreenAvailable || now.AccountSid != before.AccountSid ||
                now.BootId.Length == 0 || now.BootId == before.BootId ||
                !string.Equals(now.Machine, before.Machine, StringComparison.OrdinalIgnoreCase) ||
                !Safety.Equal(original.Connection.Fingerprint, login.Connection.Fingerprint))
                throw new UnauthorizedAccessException("The returning Windows computer or account changed.");
        }
        catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or TimeoutException or OperationCanceledException or
            System.Net.Sockets.SocketException or System.Net.WebSockets.WebSocketException or RemoteOperationException or System.Net.Http.HttpRequestException)
        { await login.CloseHeartbeatChannelAsync(); return false; }

        if (!ReferenceEquals(client, original) || terminating) throw new OperationCanceledException(ct);
        rememberSignInClient(login);
        bool pin = credential.SavedPin;
        string choose = UiText.Format(UiText.Get("AttendedChooseField"), before.Account, UiText.Get(pin ? "AttendedPin" : "AttendedPassword"));
        client = login; sessionGeneration++; selectingSignInField = true; heartbeatHealthy = true;
        SelectControllerPage(1); progress.Hide(); SetFooterMessage(() => choose); RefreshFooter();
        restartWithApproval.Text = UiText.Cancel; restartWithApproval.Enabled = true;
        _ = StartStreamAsync();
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
                if (field.Length == 0 || !liveFrameFresh) { await Task.Delay(500, ct); continue; }
                using var approval = new RestartSignInForm(before.Machine, true, pin);
                using var close = ct.Register(() => { if (approval.IsHandleCreated && !approval.IsDisposed) approval.BeginInvoke(approval.Close); });
                if (approval.ShowDialog(this) != Forms.DialogResult.OK) { lifetime.Cancel(); ct.ThrowIfCancellationRequested(); }
                string prompt = UiText.Format(UiText.Get("AttendedUnlockTitle"), before.Machine) + " · " + before.Account;
                bool verified = await credential.UseAfterVerificationAsync(Handle, prompt, async (bytes, savedPin) =>
                {
                    ct.ThrowIfCancellationRequested();
                    if (savedPin != pin || !ReferenceEquals(client, login) || !Safety.Equal(field, await ReadSignInFieldAsync(login, ct)))
                        throw new InvalidOperationException(UiText.Get("AttendedCheckLogin"));
                    // This is one operator-approved use of the existing viewer channel, never a queued or retried input.
                    RemoteClient.Require(await login.SendInputAsync(new { kind = "text", text = Encoding.UTF8.GetString(bytes.Span), focusedPasswordField = field }, ct));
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
                // Keep the viewer available on rejection. Each further attempt requires a new explicit approval.
                for (int i = 0; i < 12; i++)
                {
                    await Task.Delay(500, ct);
                    try { _ = await ReadSignInFieldAsync(login, ct); }
                    catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or RemoteOperationException or System.Net.Sockets.SocketException or OperationCanceledException)
                    { return true; }
                }
                using var correction = new RestartSignInForm(before.Machine, false, credential.SavedPin, correcting: true);
                using var stopCorrection = ct.Register(() => { if (correction.IsHandleCreated && !correction.IsDisposed) correction.BeginInvoke(correction.Close); });
                if (correction.ShowDialog(this) != Forms.DialogResult.OK) { lifetime.Cancel(); ct.ThrowIfCancellationRequested(); }
                if (correction.Entered.Length > 0) credential.Save(correction.Entered, correction.IsPin);
                pin = credential.SavedPin;
            }
            return true;
        }
        finally
        {
            selectingSignInField = false;
            restartWithApproval.Text = UiText.Get("AttendedAction");
            if (ReferenceEquals(client, login))
            {
                StopStream(() => UiText.RestoringSupport); InvalidateInputSession();
                heartbeatHealthy = liveFrameFresh = false; sessionGeneration++; client = original;
            }
            await login.CloseInputChannelAsync(); await login.CloseHeartbeatChannelAsync();
            if (!progress.IsDisposed && !ct.IsCancellationRequested) progress.Show(this);
            RefreshPowerControls();
        }
    }

    private static async Task<string> ReadSignInFieldAsync(RemoteClient login, CancellationToken ct)
    {
        var status = RemoteClient.Require(await login.CallAsync("status", new { focusedPasswordField = true }, ct, seconds: 5));
        if (!status.GetProperty("signedOut").GetBoolean()) throw new IOException("Windows left the sign-in screen.");
        return status.Str("field");
    }
}
