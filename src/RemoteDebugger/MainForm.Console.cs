using System.Diagnostics;
using System.Security.Principal;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private async Task<bool> FollowConsoleAsync(RemoteClient old, Peer peer, WindowsConsolePosition previous, CancellationToken ct)
    {
        heartbeatHealthy = false;
        StopStream(() => UiText.Reconnecting);
        InvalidateInputSession();
        ClearDisplayedFrame();
        inputRecoveryTimer.Stop();
        action?.Cancel();
        fileTransferLifetime?.Cancel();
        int generation = ++operationGeneration;
        UpdateHeader(); RefreshControllerControls(); RefreshFooter();
        bool Current() => !ct.IsCancellationRequested && !quitting && !terminating && !IsDisposed && supportSession &&
            isUpdateAdmin && PrivateInternet && ReferenceEquals(client, old) && selectedPeer?.Fingerprint == peer.Fingerprint &&
            generation == operationGeneration;
        RemoteClient? paired = null;
        try
        {
            var change = await previous.WaitForChangeAsync(peer.Fingerprint, async token =>
            {
                var fresh = await FindDevicesAsync(900, token);
                peer = PeerDiscovery.Rebind(peer, fresh.Peers) ?? throw new IOException("Windows receiver is restarting.");
                if (!Current() || peer.IsAndroid) throw new UnauthorizedAccessException();
                return await RemoteClient.ForDiscoveredPeer(peer, root).AdminRequestAsync("admin.inspect", token, new { versionOnly = true });
            }, ct);
            if (change == null || !Current()) return false;
            var next = RemoteClient.ForDiscoveredPeer(peer, root);
            next.SetPairedConnection(await PairingTransport.PairAsync(next.Connection, "", ct, root, consoleChangeId: change));
            paired = next;
            var heartbeat = await next.HeartbeatAsync(ct);
            if (!Current() || !RemoteClient.CompatibleTarget(next.Connection, heartbeat)) return false;
            next.ScreenShareOnly = heartbeat.GetProperty("screenShareOnly").GetBoolean();
            next.SignInDesktopInput = WindowsConsolePosition.Read(heartbeat)?.SignedOut == true;
            next.RouteFailed = RecordRouteFailure;
            next.Save(ConnectionPath);
            selectedPeer = peer;
            host.SetText(peer.Host);
            ReplaceControllerClient(next);
            heartbeatHealthy = true;
            clientUpToDate = RemoteClient.BinaryMatched(heartbeat);
            diagnostics.Record(previous.SignedOut ? "windows_sign_in" : "windows_sign_out", DiagnosticContext());
            StartHeartbeat();
            UpdateHeader(); RefreshControllerControls(); RefreshFooter();
            if (controllerPages.SelectedIndex == 1) _ = StartStreamAsync();
            _ = LoadMonitorsAsync(generation);
            return true;
        }
        catch (Exception ex)
        {
            if (Current()) RecordIncident("console_transition_failed", ex);
            return false;
        }
        finally
        {
            if (paired != null && !ReferenceEquals(client, paired)) _ = EndSessionBestEffortAsync(paired);
            if (ReferenceEquals(client, paired) && paired != null)
                _ = Task.WhenAll(old.CloseHeartbeatChannelAsync(), old.CloseInputChannelAsync(), old.CloseUpdateChannelAsync());
        }
    }

    private int receiverSession;
    private bool consolePaused, consoleBusy;
    private long nextConsoleRetry;
    private static bool InstallingUpdate => UpdateTrial.IsPending || File.Exists(WindowsFeed.Pending);

    private int RegisteredReceiverSession()
    {
        if (loopbackOnly || !startAgentOnLaunch || !string.Equals(root, Vault.DefaultRoot, StringComparison.OrdinalIgnoreCase) ||
            !string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase) ||
            InternetSettings.Load(root) is not { IsProtected: true } profile ||
            PrivateAccess.IsRemoved(root, profile)) return 0;
        using var process = Process.GetCurrentProcess();
        // A private desktop awaiting local repair must also release its listener when switched away.
        if (!File.Exists(SupportPlatformPaths.ConfigurationPath)) return SupportInstaller.HasMachineUpdater ? process.SessionId : 0;
        using var identity = WindowsIdentity.GetCurrent();
        var config = JsonSerializer.Deserialize<SupportConfiguration>(File.ReadAllText(SupportPlatformPaths.ConfigurationPath), Json.Options);
        if (config == null || config.RegisteredUserSid != identity.User?.Value ||
            !string.Equals(config.RegisteredApplicationPath, Environment.ProcessPath, StringComparison.OrdinalIgnoreCase)) return 0;
        return process.SessionId;
    }

    // Locking does not change the console session. Windows may temporarily report no console during a switch.
    internal static bool ConsoleReceiverChangeDue(int session, uint console, bool hasReceiver, bool paused) =>
        session > 0 && (hasReceiver ? paused || console is > 0 and < uint.MaxValue && console != session
                                   : paused && console == session);

    private async Task SyncConsoleReceiverAsync()
    {
        // Release the inactive tray so a repaired machine can show its ready tray on return.
        if (machineReceiver && startInTray && !isUpdateAdmin && !quitting && !Visible)
        {
            using var self = Process.GetCurrentProcess();
            if (ConsoleReceiverChangeDue(self.SessionId, InteractiveProcessLauncher.ActiveConsoleSessionId, true, false)) RequestQuit();
            return;
        }
        if (receiverSession == 0 || consoleBusy || quitting || shutdownStarted || terminating || suppressTerminationEvent ||
            changingAdminMaintenance || Environment.TickCount64 < nextConsoleRetry ||
            !ConsoleReceiverChangeDue(receiverSession, InteractiveProcessLauncher.ActiveConsoleSessionId, agent != null, consolePaused) ||
            InstallingUpdate || agent is { } current && (current.Session.State == "updating" ||
                IsOngoingUpdate(current.UpdateProgress))) return;
        consoleBusy = true;
        try
        {
            if (agent != null)
            {
                consolePaused = true;
                if (!await StopAgentAsync()) nextConsoleRetry = Environment.TickCount64 + 2000;
                return;
            }

            nextConsoleRetry = Environment.TickCount64 + 2000;
            if (!adminMaintenanceEnabled || !HasConfiguredPrivateSupport() || RegisteredReceiverSession() != receiverSession) return;
            await UnattendedSupport.ClaimDesktopAsync(root);
            if (quitting || shutdownStarted || IsDisposed || InstallingUpdate || !adminMaintenanceEnabled ||
                InteractiveProcessLauncher.ActiveConsoleSessionId != receiverSession || !HasConfiguredPrivateSupport())
            {
                UnattendedSupport.TakeHandoff();
                if (UnattendedSupport.TakeDesktopTransport() != null) await UnattendedSupport.ReleaseDesktopAsync();
                return;
            }
            consolePaused = false;
            StartAgent();
            if (agent == null) { consolePaused = true; return; }
            nextConsoleRetry = 0;
            _ = PrepareAgentAsync();
        }
        catch (Exception ex) { Trace.WriteLine("Console receiver transition deferred: " + ex.GetType().Name); }
        finally { consoleBusy = false; }
    }
}
