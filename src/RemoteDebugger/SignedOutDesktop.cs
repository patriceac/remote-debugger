using System.ComponentModel;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

internal static class SignedOutDesktop
{
    [ThreadStatic] private static bool bound;
    // Reset the display idle timer once. No simulated input or persistent power hold.
    internal static void WakeDisplay() => _ = SetThreadExecutionState(0x00000002 /* ES_DISPLAY_REQUIRED */);
    [DllImport("kernel32.dll")] private static extern uint SetThreadExecutionState(uint flags);
    [DllImport("user32.dll", EntryPoint = "DefWindowProcW")]
    private static extern nint DefWindowProc(nint window, uint message, nuint command, nint parameter);
    [DllImport("user32.dll")] private static extern nint GetDesktopWindow();
    [DllImport("user32.dll")] private static extern nint GetForegroundWindow();
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(nint window, out uint pid);
    internal static volatile string ClockState = "waiting";
#if RD_NATIVE_DESKTOP
    private static class Session
    {
        internal delegate int Verify(int session, int owner, [MarshalAs(UnmanagedType.LPWStr)] string path, int length, int clock);
        internal delegate int Current(int session, int locked);
        internal delegate int State(int session);
        internal delegate int Query();
        internal delegate int Guard(long started, int captured);
        internal static readonly Verify Image = NativeFrames.Export<Verify>("rd_signin_image");
        internal static readonly Current Active = NativeFrames.Export<Current>("rd_signin_current");
        internal static readonly State Locked = NativeFrames.Export<State>("rd_signin_locked");
        internal static readonly Query Ending = NativeFrames.Export<Query>("rd_session_ending");
        internal static readonly Guard Clock = NativeFrames.Export<Guard>("rd_signin_clock");
    }

    internal static bool SessionEnding => Session.Ending() != 0;
    internal static bool IsClock(int session, int owner, string? image) =>
        image != null && Session.Image(session, owner, image, image.Length, 1) == 1;
    internal static bool IsLogonUi(int session, int owner, string? image) =>
        image != null && Session.Image(session, owner, image, image.Length, 0) == 1;
#else
    [DllImport("user32.dll")] private static extern int GetSystemMetrics(int index);
    internal static bool SessionEnding => GetSystemMetrics(0x2000 /* SM_SHUTTINGDOWN */) != 0;
    internal static readonly string ClockImage = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows),
        "SystemApps", "Microsoft.LockApp_cw5n1h2txyewy", "LockApp.exe");
    internal static bool IsClock(int session, int owner, string? image) =>
        session > 0 && session == owner && ClockImage.Equals(image, StringComparison.OrdinalIgnoreCase);

    // The Winlogon desktop can also contain elevation prompts. Only the Windows
    // sign-in UI in the active physical session may supply a transition picture.
    internal static bool IsLogonUi(int session, int owner, string? image) =>
        session > 0 && session == owner && string.Equals(image, Path.Combine(Environment.SystemDirectory, "LogonUI.exe"),
            StringComparison.OrdinalIgnoreCase);
#endif

    internal static EncodedJpeg? CaptureLogonUi(int session, GdiFrameBuffer pixels, CaptureBuffer scaler, Action<string> stage, out bool blank)
    {
        blank = false;
#if RD_NATIVE_DESKTOP
        bool Current() => Session.Active(session, UnattendedSupport.LockScreenSession ?? 0) == 1;
#else
        bool Current() => InteractiveProcessLauncher.ActiveConsoleSessionId == session &&
            DesktopCapture.OnSignInDesktop &&
            (UnattendedSupport.LockScreenSession is not { } locked ||
                session == locked && InteractiveProcessLauncher.SessionLocked(locked) == true);
#endif
        stage("foreground");
        if (!bound || !UnattendedSupport.IsWorker || UnattendedSupport.IsPresence || !Current()) return null;
        var window = GetForegroundWindow();
        if (window == 0 || GetWindowThreadProcessId(window, out var pid) == 0) return null;
        using var owner = System.Diagnostics.Process.GetProcessById((int)pid);
        if (!ProcessIdentity.ProcessIdToSessionId(owner.Id, out int ownerSession) ||
            !IsLogonUi(session, ownerSession, owner.MainModule?.FileName) || !Current()) return null;
        stage("layout");
#if RD_NATIVE_DESKTOP
        var (bounds, _, layout) = NativeCapture.DisplayAt(0);
#else
        var screens = System.Windows.Forms.Screen.AllScreens;
        if (screens.Length == 0) return null;
        var bounds = screens[0].Bounds;
        var layout = DesktopCapture.LayoutId();
#endif
        bool SameWindow()
        {
            stage("desktop_check");
            if (!Current()) return false;
            stage("window_check");
            return window == GetForegroundWindow() && !owner.HasExited &&
                GetWindowThreadProcessId(window, out var current) != 0 && current == pid;
        }
        if (!SameWindow()) return null;
        stage("copy");
        var captured = DateTimeOffset.UtcNow;
        var start = System.Diagnostics.Stopwatch.GetTimestamp();
        // A persistent DC follows the bound desktop without rebuilding a duplicator on every switch.
        var bitmap = pixels.Capture(bounds);
        if (!SameWindow()) return null;
        stage("layout_check");
        if (layout != DesktopCapture.LayoutId()) return null;
        if (!DesktopCapture.HasVisiblePixels(bitmap)) { blank = true; return null; }
        stage("encode");
        using var image = new CapturedDesktop(scaler.PrepareJpeg(bitmap), captured,
            new(bounds.X, bounds.Y, bounds.Width, bounds.Height, layout), "",
            System.Diagnostics.Stopwatch.GetElapsedTime(start).TotalMilliseconds, OwnsBitmap: false);
        var jpeg = DesktopCapture.EncodeJpeg(image, 1280, 68, 0, includeBase64: false);
        return SameWindow() ? jpeg : null;
    }

    internal sealed class ClockGuard
    {
#if RD_NATIVE_DESKTOP
        internal bool Take(long session) => Session.Clock(session, 0) == 1;
        internal void FrameCaptured(long session) => Session.Clock(session, 1);
#else
        private long dismissed;
        internal bool Take(long session) => session > 0 && Interlocked.Exchange(ref dismissed, session) != session;
        internal void FrameCaptured(long session) => Interlocked.CompareExchange(ref dismissed, 0, session);
#endif
    }
    internal static readonly ClockGuard Clock = new();
    internal static bool DismissClock(long started)
    {
        if (UnattendedSupport.LockScreenSession is not { } session || started <= 0 ||
            !DesktopCapture.UserDesktopIsActive) return false;
        ClockState = "no foreground";
        var window = GetForegroundWindow();
        if (window == 0 || GetWindowThreadProcessId(window, out var pid) == 0) return false;
        try
        {
            using var owner = System.Diagnostics.Process.GetProcessById((int)pid);
            ClockState = "unverified foreground";
            if (!IsClock(session, owner.SessionId, owner.MainModule?.FileName)) return false;
            ClockState = "clock changed";
            if (!LockedConsole(session) ||
                !DesktopCapture.UserDesktopIsActive || window != GetForegroundWindow() ||
                GetWindowThreadProcessId(window, out var current) == 0 || current != pid || owner.HasExited ||
                !Clock.Take(started)) return false;
            Native.PressClockSpace();
            ClockState = "space sent";
            return true;
        }
        catch (InputBlockedException) { ClockState = "input blocked"; }
        catch (Exception ex) when (ex is Win32Exception or InvalidOperationException or ArgumentException) { ClockState = "owner unavailable"; }
        return false;
    }

#if RD_NATIVE_DESKTOP
    private static bool LockedConsole(int session) => Session.Locked(session) == 1;
#else
    private static bool LockedConsole(int session) => CanWakeLockedDisplay(session,
        InteractiveProcessLauncher.ActiveConsoleSessionId, InteractiveProcessLauncher.SessionLocked(session));
    internal static bool CanWakeLockedDisplay(int? session, uint active, bool? locked) =>
        session is > 0 && session == active && locked == true;
#endif

    internal static void WakeLockedDisplay()
    {
        if (UnattendedSupport.LockScreenSession is not { } session || !LockedConsole(session)) return;
        WakeDisplay();
        // Ask Windows to power on the monitor. Never send input or switch desktops.
        _ = DefWindowProc(GetDesktopWindow(), 0x0112 /* WM_SYSCOMMAND */, 0xF170 /* SC_MONITORPOWER */, -1);
    }
    internal static bool IsPrivileged => UnattendedSupport.IsWorker;
    internal static bool NeedsDispatch => IsPrivileged && !bound;
    internal static Point Pointer()
    {
        if (!GetCursorPos(out var point)) throw new Win32Exception(Marshal.GetLastWin32Error());
        return point;
    }

    private static void Bind(ref nint desktop)
    {
        desktop = OpenInputDesktop(0, false, 0x01FF);
        if (desktop == 0 || !SetThreadDesktop(desktop)) throw new Win32Exception(Marshal.GetLastWin32Error());
        bound = true;
        CheckDesktop();
    }

    private static void CheckDesktop()
    {
#if RD_NATIVE_DESKTOP
        if (UnattendedSupport.IsWorker && Session.Active((int)InteractiveProcessLauncher.ActiveConsoleSessionId,
                UnattendedSupport.LockScreenSession ?? 0) != 1)
#else
        if (UnattendedSupport.IsWorker && (!DesktopCapture.OnSignInDesktop ||
            UnattendedSupport.LockScreenSession is { } session && (InteractiveProcessLauncher.ActiveConsoleSessionId != session ||
                InteractiveProcessLauncher.SessionLocked(session) != true)))
#endif
            throw new InputBlockedException("Waiting for the registered Windows desktop agent.");
    }

    // One authenticated service stream owns one thread and DC. It never samples
    // proactively: the next pull comes only after the previous frame is consumed.
    internal sealed class Reader : IDisposable
    {
        private readonly System.Collections.Concurrent.BlockingCollection<Action<GdiFrameBuffer>> pulls = new(1);
        private readonly Thread thread;
        private readonly int session;
        private readonly int? locked = UnattendedSupport.LockScreenSession;
        private nint desktop;

        internal Reader()
        {
            if (!UnattendedSupport.IsWorker || !UnattendedSupport.ServiceDesktopWorker || UnattendedSupport.IsPresence ||
                !ProcessIdentity.ProcessIdToSessionId(Environment.ProcessId, out session) || session <= 0)
                throw new InputBlockedException("Not a sign-in capture worker.");
            thread = new Thread(() =>
            {
                using var surface = new GdiFrameBuffer();
                foreach (var pull in pulls.GetConsumingEnumerable()) pull(surface);
            }) { IsBackground = true, Name = "Remote Debugger sign-in video" };
            thread.Start();
        }

        private void Validate()
        {
            if (session != InteractiveProcessLauncher.ActiveConsoleSessionId || locked != UnattendedSupport.LockScreenSession)
                throw new InputBlockedException("The Windows console changed.");
            CheckDesktop();
        }

        // The sender serializes pulls. Return the DC on its owning thread as soon
        // as Winlogon leaves the foreground, even if the resolution stays the same.
        private bool sampled;
        internal void ReleaseScreen()
        {
            if (!sampled) return;
            pulls.Add(static surface => surface.Release());
            sampled = false;
        }

        internal BitmapCaptureResult Capture(int monitor, string? previous, CaptureBuffer buffer, bool waiting)
        {
            sampled = true;
            var result = new TaskCompletionSource<BitmapCaptureResult>();
            pulls.Add(surface =>
            {
                try
                {
                    if (!bound) Bind(ref desktop);
                    Validate();
                    // While Winlogon is black, check visibility without hashing each frame.
                    var image = DesktopCapture.CaptureBound(monitor, waiting ? null : previous, buffer, surface,
                        trackChanges: !waiting && previous != null);
                    Validate();
                    if (waiting && image.Capture is { } picture && !DesktopCapture.HasVisiblePixels(picture.Bitmap))
                        image = new(null, previous ?? "");
                    result.SetResult(image);
                }
                catch (Exception ex) { result.SetException(ex); }
            });
            return result.Task.GetAwaiter().GetResult();
        }

        public void Dispose()
        {
            pulls.CompleteAdding();
            thread.Join();
            pulls.Dispose();
            if (desktop != 0) CloseDesktop(desktop);
        }
    }

    internal static T Invoke<T>(Func<T> action)
    {
        if (!NeedsDispatch) return action();
        T result = default!;
        ExceptionDispatchInfo? error = null;
        IntPtr desktop = IntPtr.Zero;
        // A fresh thread owns no windows or hooks. Bind before any USER/GDI work,
        // and release the handle after the thread exits, including desktop changes.
        var thread = new Thread(() =>
        {
            try
            {
                Bind(ref desktop);
                result = action();
            }
            catch (Exception ex) { error = ExceptionDispatchInfo.Capture(ex); }
        }) { IsBackground = true, Name = "Remote Debugger sign-in desktop" };
        thread.Start();
        thread.Join();
        if (desktop != IntPtr.Zero) CloseDesktop(desktop);
        error?.Throw();
        return result;
    }

    [DllImport("user32.dll", SetLastError = true)] private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll", SetLastError = true)] private static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32.dll")] private static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", SetLastError = true)] private static extern bool GetCursorPos(out Point point);
}
