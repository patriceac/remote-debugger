using System.ComponentModel;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

internal static class SignedOutDesktop
{
    [ThreadStatic] private static bool bound;
    internal static bool IsHelper { get; set; }
    // Reset the display idle timer once. No simulated input or persistent power hold.
    internal static void WakeDisplay() => _ = SetThreadExecutionState(0x00000002 /* ES_DISPLAY_REQUIRED */);
    [DllImport("kernel32.dll")] private static extern uint SetThreadExecutionState(uint flags);
    [DllImport("user32.dll", EntryPoint = "DefWindowProcW")]
    private static extern nint DefWindowProc(nint window, uint message, nuint command, nint parameter);
    [DllImport("user32.dll")] private static extern nint GetDesktopWindow();
    [DllImport("user32.dll")] private static extern nint GetForegroundWindow();
    [DllImport("user32.dll")] private static extern int GetSystemMetrics(int index);
    internal static bool SessionEnding => GetSystemMetrics(0x2000 /* SM_SHUTTINGDOWN */) != 0;
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(nint window, out uint pid);
    internal static volatile string ClockState = "waiting";
    internal static readonly string ClockImage = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows),
        "SystemApps", "Microsoft.LockApp_cw5n1h2txyewy", "LockApp.exe");
    internal static bool IsClock(int session, int owner, string? image) =>
        session > 0 && session == owner && ClockImage.Equals(image, StringComparison.OrdinalIgnoreCase);

    // The Winlogon desktop can also contain elevation prompts. Only the Windows
    // sign-in UI in the active physical session may supply a transition picture.
    internal static bool IsLogonUi(int session, int owner, string? image) =>
        session > 0 && session == owner && string.Equals(image, Path.Combine(Environment.SystemDirectory, "LogonUI.exe"),
            StringComparison.OrdinalIgnoreCase);

    internal static EncodedJpeg? CaptureLogonUi(int session, GdiFrameBuffer pixels, CaptureBuffer scaler, Action<string> stage, out bool blank)
    {
        blank = false;
        bool Current() => InteractiveProcessLauncher.ActiveConsoleSessionId == session &&
            DesktopCapture.OnSignInDesktop &&
            (UnattendedSupport.LockScreenSession is not { } locked ||
                session == locked && InteractiveProcessLauncher.SessionLocked(locked) == true);
        stage("foreground");
        if (!bound || !UnattendedSupport.IsWorker || UnattendedSupport.IsPresence || !Current()) return null;
        var window = GetForegroundWindow();
        if (window == 0 || GetWindowThreadProcessId(window, out var pid) == 0) return null;
        using var owner = System.Diagnostics.Process.GetProcessById((int)pid);
        if (!ProcessIdentity.ProcessIdToSessionId(owner.Id, out int ownerSession) ||
            !IsLogonUi(session, ownerSession, owner.MainModule?.FileName) || !Current()) return null;
        stage("layout");
        var screens = System.Windows.Forms.Screen.AllScreens;
        if (screens.Length == 0) return null;
        var bounds = screens[0].Bounds;
        var layout = DesktopCapture.LayoutId();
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
        private long dismissed;
        internal bool Take(long session) => session > 0 && Interlocked.Exchange(ref dismissed, session) != session;
        internal void FrameCaptured(long session) => Interlocked.CompareExchange(ref dismissed, 0, session);
    }
    internal static readonly ClockGuard Clock = new();
    internal static void DismissClock(long started)
    {
        if (UnattendedSupport.LockScreenSession is not { } session || started <= 0 ||
            !DesktopCapture.UserDesktopIsActive) return;
        ClockState = "no foreground";
        var window = GetForegroundWindow();
        if (window == 0 || GetWindowThreadProcessId(window, out var pid) == 0) return;
        try
        {
            using var owner = System.Diagnostics.Process.GetProcessById((int)pid);
            ClockState = "unverified foreground";
            if (!IsClock(session, owner.SessionId, owner.MainModule?.FileName)) return;
            ClockState = "clock changed";
            if (!CanWakeLockedDisplay(session, InteractiveProcessLauncher.ActiveConsoleSessionId,
                    InteractiveProcessLauncher.SessionLocked(session)) ||
                !DesktopCapture.UserDesktopIsActive || window != GetForegroundWindow() ||
                GetWindowThreadProcessId(window, out var current) == 0 || current != pid || owner.HasExited ||
                !Clock.Take(started)) return;
            Native.PressClockSpace();
            ClockState = "space sent";
        }
        catch (InputBlockedException) { ClockState = "input blocked"; }
        catch (Exception ex) when (ex is Win32Exception or InvalidOperationException or ArgumentException) { ClockState = "owner unavailable"; }
    }

    internal static bool CanWakeLockedDisplay(int? session, uint active, bool? locked) =>
        session is > 0 && session == active && locked == true;

    internal static void WakeLockedDisplay()
    {
        if (UnattendedSupport.LockScreenSession is not { } session ||
            !CanWakeLockedDisplay(session, InteractiveProcessLauncher.ActiveConsoleSessionId,
                InteractiveProcessLauncher.SessionLocked(session))) return;
        WakeDisplay();
        // Ask Windows to power on the monitor. Never send input or switch desktops.
        _ = DefWindowProc(GetDesktopWindow(), 0x0112 /* WM_SYSCOMMAND */, 0xF170 /* SC_MONITORPOWER */, -1);
    }
    internal static bool IsPrivileged => UnattendedSupport.IsWorker || IsHelper;
    internal static bool NeedsDispatch => IsPrivileged && !bound && (UnattendedSupport.IsWorker || !DesktopCapture.IsAvailable);
    internal static bool UsesSystemPointer => UnattendedSupport.IsWorker || IsHelper && !DesktopCapture.IsDefaultDesktop;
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
        if (UnattendedSupport.IsWorker && (!DesktopCapture.OnSignInDesktop ||
            UnattendedSupport.LockScreenSession is { } session && (InteractiveProcessLauncher.ActiveConsoleSessionId != session ||
                InteractiveProcessLauncher.SessionLocked(session) != true)))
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

        // Only a black first frame on an already locked console starts duplication.
        // Set up the adapter off the GDI thread. All pixel reads still require a service pull.
        private Task<DxgiCapture?>? adapter;
        internal string? LockSource { get; private set; }

        private void ReleaseAdapter()
        {
            if (adapter is { } pending)
            {
                adapter = null;
                _ = pending.ContinueWith(t => { if (t.IsCompletedSuccessfully) t.Result?.Dispose(); else _ = t.Exception; },
                    TaskScheduler.Default);
            }
        }

        private BitmapCaptureResult? LockPicture(int monitor, CapturedDesktop blank, CaptureBuffer buffer, long verified)
        {
            if (locked == null || monitor < 0 || LockSource == "unavailable") return null;
            try
            {
                if (adapter == null)
                {
                    var screen = System.Windows.Forms.Screen.AllScreens[monitor];
                    LockSource = "starting";
                    adapter = Task.Run(() => Invoke(() =>
                    {
                        Validate();
                        return DxgiCapture.Create(screen.DeviceName, screen.Bounds.Size, allowGraphicsCapture: false);
                    }));
                    return null;
                }
                if (!adapter.IsCompleted) return null;
                if (adapter.GetAwaiter().GetResult() is not { } gpu) { LockSource = "unavailable"; return null; }
                LockSource = "waiting";
                Validate();
                var window = GetForegroundWindow();
                if (window == 0 || GetWindowThreadProcessId(window, out var pid) == 0) return null;
                using var owner = System.Diagnostics.Process.GetProcessById((int)pid);
                if (!IsLogonUi(session, owner.SessionId, owner.MainModule?.FileName)) return null;
                var target = buffer.Get(blank.Bitmap.Size);
                if (gpu.TryFreshFrame(target, verified) is not { } id) return null;
                Validate();
                if (owner.HasExited || GetForegroundWindow() != window || GetWindowThreadProcessId(window, out var current) == 0 ||
                    current != pid || DesktopCapture.LayoutId() != blank.Geometry.LayoutId) return null;
                if (!DesktopCapture.HasVisiblePixels(target)) { LockSource = "black"; return null; }
                LockSource = "DXGI";
                return new(blank with { Bitmap = target, Fingerprint = id, CaptureMethod = "DXGI" }, id);
            }
            catch (Exception ex) when (ex is not OutOfMemoryException)
            {
                LockSource = "unavailable";
                ReleaseAdapter();
                return null;
            }
        }

        internal BitmapCaptureResult Capture(int monitor, string? previous, CaptureBuffer buffer, bool waiting)
        {
            var result = new TaskCompletionSource<BitmapCaptureResult>();
            pulls.Add(surface =>
            {
                try
                {
                    if (!bound) Bind(ref desktop);
                    Validate();
                    var verified = System.Diagnostics.Stopwatch.GetTimestamp();
                    // A first repaint needs a visibility check, not a full monitor hash.
                    var image = DesktopCapture.CaptureBound(monitor, waiting ? null : previous, buffer, surface,
                        trackChanges: !waiting && previous != null);
                    Validate();
                    if (waiting && image.Capture is { } picture)
                    {
                        if (!DesktopCapture.HasVisiblePixels(picture.Bitmap))
                            image = LockPicture(monitor, picture, buffer, verified) ?? new(null, previous ?? "");
                        if (image.Capture != null) ReleaseAdapter();
                        Validate();
                    }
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
            ReleaseAdapter();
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
