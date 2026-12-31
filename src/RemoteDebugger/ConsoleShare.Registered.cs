using System.Diagnostics;
using System.Runtime.InteropServices;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal static partial class ConsoleShare
{
#if !RD_NATIVE_DESKTOP
    // Arguments only identify the candidate. They are never authority to run
    // a receiver. The service must have launched this exact user process and
    // must independently bind its own authenticated pipe to that identity.
    internal static bool RegisteredLaunch(string[] args, string root) =>
        args is ["--startup", "--data-root", var requested, "--local-request"] &&
        !string.IsNullOrWhiteSpace(root) && string.Equals(root, requested, StringComparison.OrdinalIgnoreCase);

    internal static bool RegisteredTransport(DesktopTransport? pipe, VerifiedProcessIdentity self) =>
        pipe is { ServiceOwned: true, NetworkProcessId: > 0, BootId: null, PendingRestartBinding: null, UserTools: false } &&
        pipe.DesktopProcess == self && self.SessionId > 0 && self.UserSid != UnattendedSupport.SystemSid;

#else
    [StructLayout(LayoutKind.Sequential)]
    private struct NoticeState { internal long Idle, NextCheck, Notified; }
    [Flags] private enum NoticeAction { Quit = 1, Clear = 2, Show = 4, Check = 8 }
    private delegate NoticeAction Poll(ref NoticeState state, long now, long started, int flags);
    private delegate int CheckTransport(int session, int networkProcess, int flags);
    private static class Receiver
    {
        internal static readonly Poll Tick = NativeFrames.Export<Poll>("rd_receiver_notice");
        internal static readonly CheckTransport Transport = NativeFrames.Export<CheckTransport>("rd_registered_transport");
    }

    internal static bool RegisteredTransport(DesktopTransport? pipe, VerifiedProcessIdentity self) =>
        pipe != null && Receiver.Transport(self.SessionId, pipe.NetworkProcessId,
            (pipe.ServiceOwned ? 1 : 0) | (pipe.DesktopProcess == self ? 2 : 0) |
            (self.UserSid != UnattendedSupport.SystemSid ? 4 : 0) | (pipe.BootId != null ? 8 : 0) |
            (pipe.PendingRestartBinding != null ? 16 : 0) | (pipe.UserTools ? 32 : 0)) == 1;

    internal static bool VerifyParent(int parent)
    {
        if (!NativeStandby.Trial || !NativeStandby.Installed || !SupportServiceRegistration.HasStandby ||
            !SupportInstaller.UpdateGuard.CanOpenTrial()) return false;
        ServiceProcessIdentity.VerifyRunningService(parent);
        return true;
    }

    internal static object ReceiverAccess()
    {
        string root = Vault.DefaultRoot;
        var profile = InternetSettings.Load(root);
        return new
        {
            @protected = profile is { IsProtected: true },
            removed = profile == null || PrivateAccess.IsRemoved(root, profile),
            admin = new UpdateAdminStore(root).IsAdmin, maintenance = AdminMaintenancePreference.Load(root),
            pending = SupportPlatform.ReplacementPendingAsync().GetAwaiter().GetResult()
        };
    }

    internal static bool ClaimReceiver()
    {
        var self = ProcessIdentity.Capture(Environment.ProcessId);
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(6));
        UnattendedSupport.ClaimDesktopAsync(Vault.DefaultRoot, timeout.Token).GetAwaiter().GetResult();
        return UnattendedSupport.HasRegisteredTransport(self);
    }

    internal static bool RunRegisteredNotice()
    {
        using var agent = new AgentServer(Vault.DefaultRoot, loopbackOnly: true);
        if (!agent.IsServiceDesktop || !agent.SupportEnabled || !SupportInstaller.UpdateGuard.CanOpenTrial()) return false;
        RunRegisteredNotice(agent, ProcessIdentity.Capture(Environment.ProcessId).SessionId);
        return true;
    }

    // No MainForm, local command listener, saved connection or network socket.
    // The existing AgentServer owns the broker pipe and rechecks every grant.
    private static void RunRegisteredNotice(AgentServer agent, int sessionId)
    {
        using var context = new Forms.ApplicationContext();
        using var shutdown = new WindowsShutdown(() => WindowsShutdown.Notify(agent));
        using var timer = new Forms.Timer { Interval = 200 };
        using var icon = MainForm.LoadApplicationIcon();
        SessionNotice? notice = null, details = null;
        Forms.NotifyIcon? tray = null;
        PowerHold? hold = null;
        DateTimeOffset? notified = null;
        NoticeState state = default;
        int stopped = 0;
        bool ending = false, checking = false;
        void ClearNotice()
        {
            notice?.Dispose(); notice = null;
            details?.Dispose(); details = null;
            tray?.Dispose(); tray = null;
        }
        async void EndSupport(object? sender, EventArgs args)
        {
            var session = agent.Session;
            if (ending || notified == null || session.StartedUtc != notified) return;
            ending = true;
            try { await agent.TerminateAsync(expected: session, explicitEnd: true); }
            catch (Exception ex) { Trace.WriteLine("Local support stop: " + ex.GetType().Name); }
            finally { context.ExitThread(); }
        }
        void ViewSession(object? sender, EventArgs args)
        {
            if (ending || agent.Session.StartedUtc != notified) return;
            if (details is { IsDisposed: false }) { details.Activate(); return; }
            if (notice is { IsDisposed: false }) notice.Close();
            details = new SessionNotice(stayOpen: true);
            details.EndSupportRequested += EndSupport;
            details.Show();
        }
        agent.TerminationRequested += _ => Interlocked.Exchange(ref stopped, 1);
        timer.Tick += async (_, _) =>
        {
            if (ending) return;
            var session = agent.Session;
            bool current = Volatile.Read(ref stopped) == 0 && agent.SupportEnabled &&
                InteractiveProcessLauncher.ActiveConsoleSessionId == sessionId;
            var actions = Receiver.Tick(ref state, Environment.TickCount64, session.StartedUtc?.UtcTicks ?? 0,
                (current ? 1 : 0) | (session.HasPaired ? 2 : 0) | (NativeStandby.Busy ? 4 : 0) |
                (checking ? 8 : 0) | (session.Connected ? 16 : 0) | (session.Ready ? 32 : 0) |
                (MainForm.IsOngoingUpdate(agent.UpdateProgress) ? 64 : 0));
            if (actions.HasFlag(NoticeAction.Quit)) { context.ExitThread(); return; }
            if (!PowerHoldPolicy.ShouldHoldForAgent(session)) { hold?.Dispose(); hold = null; }
            else if (hold == null)
                try { hold = PowerHold.Acquire(); } catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); }
            if (actions.HasFlag(NoticeAction.Clear)) ClearNotice();
            if (actions.HasFlag(NoticeAction.Show))
            {
                notified = session.StartedUtc;
                notice = new SessionNotice();
                notice.ViewSessionRequested += ViewSession;
                notice.EndSupportRequested += EndSupport;
                notice.Show();
                tray = Tray(icon, UiText.SupportActive);
                tray.Click += ViewSession;
                ShowActiveTray(tray, EndSupport);
            }
            if (!actions.HasFlag(NoticeAction.Check)) return;
            checking = true;
            try { if (!await agent.ServiceDesktopCurrentAsync()) context.ExitThread(); }
            catch (Exception) { context.ExitThread(); }
            finally { checking = false; }
        };
        try { agent.Start(); timer.Start(); Forms.Application.Run(context); }
        finally { timer.Stop(); ClearNotice(); hold?.Dispose(); }
    }
#endif
}
