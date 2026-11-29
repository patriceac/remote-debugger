using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    internal enum RestartSignInCheck { Waiting, ManualSignIn, Ready }

    internal string? AttendedRestartTarget { get; init; }
    private Func<string>? restartSignInInstruction;

    private async Task OpenAttendedRestartAsync(string machine)
    {
        var target = client;
        try
        {
            if (target == null) throw new InvalidOperationException(UiText.ConnectBeforeAction);
            var heartbeat = await target.HeartbeatAsync(default);
            if (!ReferenceEquals(target, client)) return;
            if (!string.Equals(heartbeat.Str("machine"), machine, StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException(UiText.ConnectBeforeAction);
            if (!heartbeat.GetProperty("session").GetProperty("connected").GetBoolean())
            {
                await TerminateControllerSessionAsync(remoteSessionEnded: true);
                return;
            }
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
        catch (RemoteOperationException ex) when (ex.Code is "access_denied" or "session_ended")
        {
            if (!ReferenceEquals(target, client)) return;
            diagnostics.Record("attended_restart_session_ended", DiagnosticContext(), ex.Code);
            await TerminateControllerSessionAsync(remoteSessionEnded: true);
        }
        catch (Exception ex) { Forms.MessageBox.Show(this, ex.Message, "Remote Debugger", Forms.MessageBoxButtons.OK, Forms.MessageBoxIcon.Error); }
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

    private async Task AttendSignInAsync(RemoteClient login, PowerPreflight before, RestartCredential credential, CancellationToken ct)
    {
        using var attempt = CancellationTokenSource.CreateLinkedTokenSource(ct);
        attempt.CancelAfter(TimeSpan.FromSeconds(20));
        var signIn = attempt.Token;
        try
        {
            await credential.UseAsync(async (bytes, pin) =>
            {
                string candidate = "";
                bool revealed = false;
                diagnostics.Record("restart_sign_in_waiting_for_field", DiagnosticContext());
                while (ReferenceEquals(client, login) && !terminating && !login.ScreenSwitchingDesktop)
                {
                    signIn.ThrowIfCancellationRequested();
                    if (liveFrameFresh)
                    {
                        var status = await ReadRestartSignInAsync(login, before.AccountSid, pin, signIn);
                        if (!revealed && status.LockScreen)
                        {
                            RemoteClient.Require(await login.SendInputAsync(new { kind = "revealRestartSignIn",
                                restartAccountSid = before.AccountSid, restartPin = pin }, signIn));
                            revealed = true;
                            diagnostics.Record("restart_sign_in_screen_revealed", DiagnosticContext());
                        }
                        if (PairingExchange.ValidHash(status.Field) && Safety.Equal(candidate, status.Field))
                        {
                            if (!ReferenceEquals(client, login) || terminating || login.ScreenSwitchingDesktop) return;
                            var input = RemoteClient.Require(await login.SendInputAsync(new { kind = "text",
                                text = Encoding.UTF8.GetString(bytes.Span), focusedPasswordField = status.Field,
                                restartAccountSid = before.AccountSid, restartPin = pin }, signIn));
                            if (!input.TryGetProperty("applied", out var applied) || applied.ValueKind != JsonValueKind.True) return;
                            diagnostics.Record("restart_sign_in_input_applied", DiagnosticContext(), pin ? "saved_pin" : "saved_password");
                            // Numeric PINs can submit as soon as the last character arrives.
                            if (pin) await Task.Delay(350, signIn);
                            var remaining = await ReadRestartSignInAsync(login, before.AccountSid, pin, signIn);
                            if (Safety.Equal(status.Field, remaining.Field))
                                RemoteClient.Require(await login.SendInputAsync(new { kind = "submitRestartSignIn",
                                    focusedPasswordField = status.Field, restartAccountSid = before.AccountSid, restartPin = pin }, signIn));
                            return;
                        }
                        candidate = status.Field;
                    }
                    await Task.Delay(250, signIn);
                }
            }, signIn);
        }
        catch (Exception ex) when (!ct.IsCancellationRequested && IsOptionalRestartSignInFailure(ex))
        {
            // An unavailable field or a failed attempt leaves the viewer waiting for sign-in.
        }
    }

    private static bool IsOptionalRestartSignInFailure(Exception ex) =>
        ex is IOException or TimeoutException or OperationCanceledException or RemoteOperationException or
            System.Net.Sockets.SocketException or System.Net.WebSockets.WebSocketException or System.Security.Authentication.AuthenticationException or
            System.Net.Http.HttpRequestException;

    private static async Task<(string Field, bool LockScreen)> ReadRestartSignInAsync(RemoteClient login, string accountSid, bool pin, CancellationToken ct)
    {
        var status = RemoteClient.Require(await login.CallAsync("status", new { focusedPasswordField = true,
            restartAccountSid = accountSid, restartPin = pin }, ct, seconds: 5));
        if (!status.TryGetProperty("verifiedRestartSignIn", out var verified) || verified.ValueKind != JsonValueKind.True)
            throw new IOException("Windows left the verified sign-in screen.");
        return (status.Str("field"), status.GetProperty("lockScreen").GetBoolean());
    }
}
