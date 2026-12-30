using System.Diagnostics;
using System.Runtime.InteropServices;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal static partial class ConsoleShare
{
    // Arguments only identify the candidate. They are never authority to run
    // a receiver. The service must have launched this exact user process and
    // must independently bind its own authenticated pipe to that identity.
    internal static bool RegisteredLaunch(string[] args, string root) =>
        args is ["--startup", "--data-root", var requested, "--local-request"] &&
        !string.IsNullOrWhiteSpace(root) && string.Equals(root, requested, StringComparison.OrdinalIgnoreCase);

    internal static bool RegisteredTransport(DesktopTransport? pipe, VerifiedProcessIdentity self) =>
        pipe is { ServiceOwned: true, NetworkProcessId: > 0, BootId: null, PendingRestartBinding: null, UserTools: false } &&
        pipe.DesktopProcess == self && self.SessionId > 0 && self.UserSid != UnattendedSupport.SystemSid;

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessBasicInformation
    {
        internal nint ExitStatus, Peb, Affinity, BasePriority, Id, Parent;
    }

    [DllImport("ntdll.dll")]
    private static extern int NtQueryInformationProcess(nint process, int infoClass,
        out ProcessBasicInformation info, int length, out int returned);

    internal static int RunRegisteredReceiver()
    {
        try
        {
            string root = Vault.DefaultRoot;
            using var process = Process.GetCurrentProcess();
            if (!NativeStandby.Trial || !NativeStandby.Installed || !SupportServiceRegistration.HasStandby ||
                !string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase) ||
                !SupportInstaller.UpdateGuard.CanOpenTrial() ||
                NtQueryInformationProcess(process.Handle, 0, out var info, Marshal.SizeOf<ProcessBasicInformation>(), out int size) != 0 ||
                size != Marshal.SizeOf<ProcessBasicInformation>() || info.Id != process.Id || info.Parent <= 0) return 3;
            ServiceProcessIdentity.VerifyRunningService(checked((int)info.Parent));
            var self = ProcessIdentity.Capture(process.Id);
            string name = SingleInstance.IdentityFor(self.UserSid, self.SessionId, false, null) + ".RegisteredReceiver";
            using var receiver = new Mutex(true, @"Local\" + name, out bool owner);
            if (!owner) return 0;
            try
            {
                if (InternetSettings.Load(root) is not { IsProtected: true } profile || PrivateAccess.IsRemoved(root, profile) ||
                    new UpdateAdminStore(root).IsAdmin && !AdminMaintenancePreference.Load(root) ||
                    SupportPlatform.ReplacementPendingAsync().GetAwaiter().GetResult()) return 3;
                using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(6));
                UnattendedSupport.ClaimDesktopAsync(root, timeout.Token).GetAwaiter().GetResult();
                if (!UnattendedSupport.HasRegisteredTransport(self)) return 3;
                using var agent = new AgentServer(root, loopbackOnly: true);
                if (!agent.IsServiceDesktop || !agent.SupportEnabled || !SupportInstaller.UpdateGuard.CanOpenTrial()) return 3;
                RunRegisteredNotice(agent, self.SessionId);
                return 0;
            }
            finally { receiver.ReleaseMutex(); }
        }
        catch (Exception ex) { Trace.WriteLine("Registered receiver unavailable: " + ex.GetType().Name); return 3; }
    }

    // No MainForm, local command listener, saved connection or network socket.
    // The existing AgentServer owns the broker pipe and rechecks every grant.
    private static void RunRegisteredNotice(AgentServer agent, int sessionId)
    {
        using var context = new Forms.ApplicationContext();
        using var shutdown = new WindowsShutdown(() => WindowsShutdown.Notify(agent));
        using var timer = new Forms.Timer { Interval = 200 };
        using var icon = MainForm.LoadApplicationIcon();
        SupportConnectionNotice? notice = null, details = null;
        Forms.NotifyIcon? tray = null;
        PowerHold? hold = null;
        DateTimeOffset? notified = null;
        long idle = 0, nextCheck = 0;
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
            details = new SupportConnectionNotice(stayOpen: true);
            details.EndSupportRequested += EndSupport;
            details.Show();
        }
        agent.TerminationRequested += _ => Interlocked.Exchange(ref stopped, 1);
        timer.Tick += async (_, _) =>
        {
            if (ending) return;
            var session = agent.Session;
            long now = Environment.TickCount64;
            if (Volatile.Read(ref stopped) != 0 || !agent.SupportEnabled ||
                InteractiveProcessLauncher.ActiveConsoleSessionId != sessionId ||
                MainForm.CanReleaseWorkspace(ref idle, now, session.HasPaired || NativeStandby.Busy, checking))
            { context.ExitThread(); return; }
            if (!PowerHoldPolicy.ShouldHoldForAgent(session)) { hold?.Dispose(); hold = null; }
            else if (hold == null)
                try { hold = PowerHold.Acquire(); } catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); }
            bool updating = MainForm.IsOngoingUpdate(agent.UpdateProgress);
            if (!session.HasPaired || session.StartedUtc != notified) ClearNotice();
            if (MainForm.ShouldShowConnectionNotice(session, notified, updating))
            {
                notified = session.StartedUtc;
                notice = new SupportConnectionNotice();
                notice.ViewSessionRequested += ViewSession;
                notice.EndSupportRequested += EndSupport;
                notice.Show();
                tray = Tray(icon, UiText.SupportActive);
                tray.Click += ViewSession;
                ShowActiveTray(tray);
            }
            if (checking || now < nextCheck) return;
            checking = true;
            nextCheck = now + 3000;
            try { if (!await agent.ServiceDesktopCurrentAsync()) context.ExitThread(); }
            catch (Exception) { context.ExitThread(); }
            finally { checking = false; }
        };
        try { agent.Start(); timer.Start(); Forms.Application.Run(context); }
        finally { timer.Stop(); ClearNotice(); hold?.Dispose(); }
    }
}
