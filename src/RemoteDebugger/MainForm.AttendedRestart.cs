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
        if (!continuous)
        {
            await login.PreferDirectAtSessionStartAsync(ct);
            if (!ReferenceEquals(client, original) || terminating) throw new OperationCanceledException(ct);
            client = login; sessionGeneration++;
            selectingSignInField = heartbeatHealthy = true;
            login.SignInDesktopInput = true;
            SelectControllerPage(1); progress.Hide();
            restartWithApproval.Text = UiText.Cancel; restartWithApproval.Enabled = true;
            _ = StartStreamAsync();
        }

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
        finally
        {
            if (!continuous)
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
                RefreshFooter(); RefreshPowerControls();
            }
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
