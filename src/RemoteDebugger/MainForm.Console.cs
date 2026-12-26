using System.Diagnostics;
using System.Security.Principal;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private bool DesktopToolsAvailable => client is { Connection.IsAndroid: false, DesktopReady: true, ScreenShareOnly: false };

    private async Task RefreshDesktopAsync(RemoteClient target, bool changed, bool resume, CancellationToken ct)
    {
        if (changed)
        {
            // Only the desktop changed. Keep the authenticated session and its heartbeat.
            operationGeneration++;
            if (!target.FollowsDesktop || liveStream == null)
                StopStream(() => UiText.WaitingFreshFrame, releaseInput: false);
            WaitForDesktopFrame();
            InvalidateInputSession(releaseInput: false);
            ClearControllerDesktop(keepTransition: TransitionVisible);
            LoadDiagnosticTemplate();
            transferWindow?.Hide();
            refreshingMonitorLabels = true;
            try { monitor.Items.Clear(); }
            finally { refreshingMonitorLabels = false; }
            headerCharts.Reset(); fullScreenCharts.Reset();
            var closing = target.ClearDesktopChannelsAsync();
            // The input gate serializes teardown. Keep polling for the replacement desktop in the meantime.
            if (!closing.IsCompleted && (!target.FollowsDesktop || target.DesktopReady))
                await Task.WhenAny(closing, Task.Delay(500, ct));
        }
        if (ct.IsCancellationRequested || terminating || !supportSession || !ReferenceEquals(client, target)) return;
        if (controllerPages.SelectedIndex > 1 && !DesktopToolsAvailable) SelectControllerPage(1);
        if (resume)
        {
            if (controllerPages.SelectedIndex == 1) _ = StartStreamAsync();
            _ = LoadMonitorsAsync(operationGeneration);
        }
        RefreshControllerControls();
    }

    // Time the first non-black repaint separately. No pixels are logged or delayed.
    private bool awaitingSignInPaint;
    internal static bool HasSignInPaint(Bitmap image)
    {
        for (int y = 1; y < 10; y++)
            for (int x = 1; x < 16; x++)
            {
                var pixel = image.GetPixel(image.Width * x / 16, image.Height * y / 10);
                if (Math.Max(pixel.R, Math.Max(pixel.G, pixel.B)) > 16) return true;
            }
        return false;
    }

    // Measure only images drawn by the PictureBox. Replacements before Paint
    // supersede the pending sample, and window repaints never add a frame.
    private ViewerHandoff? viewerHandoff;
    internal sealed class ViewerHandoff
    {
        internal readonly Stopwatch Clock = Stopwatch.StartNew();
        private (long Generation, bool Transition)? pending;
        private int transitions;
        private long? firstTransition, firstDesktop, blackSince;
        private long last, lastVisible, maxGap, maxVisibleGap, maxBlack;

        internal void Queue(long generation, bool transition) => pending = (generation, transition);

        internal ViewerHandoffTiming? Painted(long elapsed, Bitmap? image)
        {
            // Count an actual empty paint, not a clear superseded before WM_PAINT.
            if (image == null) { pending = null; blackSince ??= elapsed; return null; }
            if (pending == null && blackSince == null) return null;
            bool visible = HasSignInPaint(image);
            if (!visible) blackSince ??= elapsed;
            else if (blackSince is { } since) { maxBlack = Math.Max(maxBlack, elapsed - since); blackSince = null; }
            if (pending is not { } frame) return null;
            pending = null;
            maxGap = Math.Max(maxGap, elapsed - last);
            last = elapsed;
            if (frame.Transition) { transitions++; firstTransition ??= elapsed; }
            else firstDesktop ??= elapsed;
            if (!visible) return null;
            maxVisibleGap = Math.Max(maxVisibleGap, elapsed - lastVisible);
            lastVisible = elapsed;
            return frame.Transition ? null : new(frame.Generation, transitions, firstTransition,
                firstDesktop ?? elapsed, elapsed, maxGap, maxVisibleGap, maxBlack);
        }
    }

    private RemoteClient.WindowsPreview? displayedTransition;
    private long transitionReceived;
    private bool TransitionVisible => displayedTransition != null && !liveFrameFresh && geometry == null && displayedFrame != null &&
        heartbeatHealthy && supportSession && liveStream is { IsCancellationRequested: false } &&
        client is { FollowsDesktop: true } owner && displayedTransition.Visible(owner.TransitionWindow,
            owner.ScreenSwitchingDesktop && owner.TransitionSource == displayedTransition, Environment.TickCount64 - transitionReceived);

    private async Task ExpireTransitionAsync(RemoteClient.WindowsPreview source)
    {
        while (displayedTransition == source && !IsDisposed)
        {
            if (!TransitionVisible) { ClearTransition(); return; }
            await Task.Delay(50);
        }
    }

    private void ClearTransition()
    {
        if (displayedTransition == null) return;
        displayedTransition = null;
        ClearDisplayedFrame();
        if (liveStream != null)
        {
            streamOverlay.Visible = false;
            streamStatus.SetText(() => UiText.WaitingFreshFrame);
            RefreshInputStatus();
        }
    }

    private void WaitForDesktopFrame(bool replacingNow = false)
    {
        if (liveFrameFresh)
        {
            viewerHandoff = new();
            diagnostics.Record("desktop_handoff_started", DiagnosticContext());
        }
        liveFrameFresh = liveBadge.Visible = false;
        ClearReconnectWarning();
        if (replacingNow || TransitionVisible) return;
        displayedTransition = null;
        geometry = null;
        ClearDisplayedFrame();
        streamOverlay.Visible = false;
        streamStatus.SetText(() => UiText.WaitingFreshFrame);
        RefreshInputStatus();
    }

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
            next.ObserveDesktopHeartbeat(heartbeat);
            if (next.DesktopGeneration == 0) next.SignInDesktopInput = WindowsConsolePosition.Read(heartbeat)?.SignedOut == true;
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
    private long nextDesktopCheck;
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
            InstallingUpdate || agent is { } current && (current.Session.State == "updating" ||
                IsOngoingUpdate(current.UpdateProgress))) return;
        bool switching = ConsoleReceiverChangeDue(receiverSession, InteractiveProcessLauncher.ActiveConsoleSessionId, agent != null, consolePaused);
        if (!switching && (agent?.IsServiceDesktop != true || Environment.TickCount64 < nextDesktopCheck)) return;
        consoleBusy = true;
        try
        {
            if (!switching && agent is { } attached)
            {
                nextDesktopCheck = Environment.TickCount64 + 3000;
                if (await attached.ServiceDesktopCurrentAsync() || !ReferenceEquals(agent, attached) || quitting || InstallingUpdate) return;
                attached.Dispose();
                agent = null;
                consolePaused = true;
            }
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
