using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Windows.Automation;
using System.Text.Json;
using Microsoft.Win32;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class InputBlockedException(string message) : UnauthorizedAccessException(message);

public static partial class Native
{
#if !RD_NATIVE_DESKTOP
    [DllImport("kernel32.dll")] public static extern bool AttachConsole(uint processId);
#endif
    [DllImport("user32.dll")] private static extern bool LockWorkStation();
    internal static async Task<bool> TryLockScreenAsync(CancellationToken ct)
    {
        using var process = Process.GetCurrentProcess();
        int sessionId = process.SessionId;
        if (InteractiveProcessLauncher.SessionLocked(sessionId) == true) return true;
        if (!DesktopCapture.UserDesktopIsActive || !LockWorkStation()) return false;
        // LockWorkStation only queues the request. Confirm this agent's own session before disconnecting.
        for (int i = 0; i < 30; i++)
        {
            await Task.Delay(100, ct);
            if (InteractiveProcessLauncher.SessionLocked(sessionId) == true) return true;
        }
        return false;
    }
#if !RD_NATIVE_DESKTOP
    [DllImport("user32.dll")] private static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] private static extern IntPtr GetShellWindow();
#endif
    [DllImport("user32.dll")] private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    private delegate bool EnumWindowCallback(IntPtr window, IntPtr parameter);
    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumWindowCallback callback, IntPtr parameter);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr window, System.Text.StringBuilder text, int length);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr window, System.Text.StringBuilder text, int length);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr window, out RECT rect);
    [StructLayout(LayoutKind.Sequential)] private struct RECT { public int Left, Top, Right, Bottom; }
    public sealed record NativeWindow(long Handle, int Pid, string Name, string Class, int X, int Y, int Width, int Height, bool Foreground);
    public static NativeWindow[] NativeWindows()
    {
        var list = new List<NativeWindow>(); IntPtr foreground = GetForegroundWindow();
        EnumWindows((window, _) => { if (!IsWindowVisible(window)) return true; var name = new System.Text.StringBuilder(512); var type = new System.Text.StringBuilder(256); GetWindowText(window, name, 512); GetClassName(window, type, 256); GetWindowRect(window, out var r); GetWindowThreadProcessId(window, out uint pid); list.Add(new NativeWindow(window.ToInt64(), (int)pid, name.ToString(), type.ToString(), r.Left, r.Top, r.Right - r.Left, r.Bottom - r.Top, window == foreground)); return true; }, IntPtr.Zero);
        return list.ToArray();
    }
    public static void FocusWindow(int pid) => Focus(pid);
#if !RD_NATIVE_DESKTOP
    [DllImport("user32.dll")] private static extern bool ShowWindow(IntPtr hWnd, int cmd);
    [DllImport("user32.dll")] private static extern bool BringWindowToTop(IntPtr hWnd);
    [DllImport("kernel32.dll")] private static extern uint GetCurrentThreadId();
    [DllImport("user32.dll", SetLastError = true)] private static extern bool AttachThreadInput(uint current, uint other, bool attach);
    [DllImport("user32.dll")] private static extern bool PeekMessage(IntPtr message, IntPtr window, uint min, uint max, uint remove);
    [DllImport("user32.dll")] private static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll", SetLastError = true)] private static extern uint SendInput(uint count, INPUT[] inputs, int size);
    [StructLayout(LayoutKind.Sequential)] private struct INPUT { public uint type; public UNION data; }
    [StructLayout(LayoutKind.Explicit)] private struct UNION { [FieldOffset(0)] public MOUSE mouse; [FieldOffset(0)] public KEY key; }
    [StructLayout(LayoutKind.Sequential)] private struct MOUSE { public int x, y; public uint data, flags, time; public UIntPtr extra; }
    [StructLayout(LayoutKind.Sequential)] private struct KEY { public ushort vk, scan; public uint flags, time; public UIntPtr extra; }
#endif
    public static bool IsElevated() => new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator);
    private static IntPtr Focus(int pid)
    {
        DesktopCapture.RequireDesktop();
        if (pid == 0) return GetForegroundWindow();
        using var p = Process.GetProcessById(pid); IntPtr h = p.MainWindowHandle; if (h == IntPtr.Zero) throw new InvalidOperationException("The process has no main window.");
#if RD_NATIVE_DESKTOP
        if (InputApi.Focus(pid, h) != 1) throw new InvalidOperationException("Windows refused foreground focus; no input was sent.");
        return h;
#else
        ShowWindow(h, 9); SetForegroundWindow(h);
        GetWindowThreadProcessId(GetForegroundWindow(), out uint initiallyFocused);
        if (initiallyFocused != pid)
        {
            // Join the foreground input queue briefly; never inject a key to steal focus.
            uint current = GetCurrentThreadId(), foreground = GetWindowThreadProcessId(GetForegroundWindow(), out _);
            IntPtr message = Marshal.AllocHGlobal(64); try { PeekMessage(message, IntPtr.Zero, 0, 0, 0); } finally { Marshal.FreeHGlobal(message); }
            bool attached = foreground != 0 && current != foreground && AttachThreadInput(current, foreground, true);
            try { BringWindowToTop(h); SetForegroundWindow(h); }
            finally { if (attached) AttachThreadInput(current, foreground, false); }
        }
        Thread.Sleep(120);
        GetWindowThreadProcessId(GetForegroundWindow(), out uint focused);
        if (focused != pid) throw new InvalidOperationException("Windows refused foreground focus; no input was sent."); return h;
#endif
    }
#if RD_NATIVE_DESKTOP
    private static class SignIn
    {
        internal delegate int Verify([MarshalAs(UnmanagedType.LPWStr)] string expectedSid, int length, int pin);
        internal static readonly Verify Tile = NativeFrames.Export<Verify>("rd_signin_tile");
    }
#else
    private static readonly Guid PinProvider = new("D6886603-9D2F-4EB2-B667-1971041FA96B");
    private static readonly Guid PasswordProvider = new("60B78E88-EAD8-445C-9CFD-0B87F74EA6CD");
    internal static bool MatchesRestartSignInTile(string expectedSid, string? selectedSid, string? provider, bool pin) =>
        expectedSid.Length > 0 && string.Equals(expectedSid, selectedSid, StringComparison.OrdinalIgnoreCase) &&
        Guid.TryParse(provider, out var selectedProvider) && selectedProvider == (pin ? PinProvider : PasswordProvider);
#endif

    // Inspect identity and focus only. Windows owns and validates the field contents.
    internal static (string Field, bool LockScreen) RestartSignInStatus(JsonElement request)
    {
        if (UnattendedSupport.ReturningRestart?.RestoreUnlocked != true || UnattendedSupport.DesktopPending || !request.TryGetProperty("restartPin", out var pin) ||
            pin.ValueKind is not (JsonValueKind.True or JsonValueKind.False)) return ("", false);
        if (SignedOutDesktop.NeedsDispatch) return SignedOutDesktop.Invoke(() => RestartSignInStatus(request));
        try
        {
            var field = AutomationElement.FocusedElement;
            if (field?.Current.IsPassword != true)
            {
                // Winlogon can draw its lock backdrop without a foreground LockApp window.
                var focusedControl = field?.Current.ControlType;
                return ("", focusedControl != ControlType.Edit);
            }
            if (!field.Current.IsEnabled || !field.Current.HasKeyboardFocus) return ("", false);
            GetWindowThreadProcessId(GetForegroundWindow(), out uint foreground);
            if (foreground == 0 || field.Current.ProcessId != foreground) return ("", false);
            using var process = Process.GetProcessById((int)foreground);
#if RD_NATIVE_DESKTOP
            string sid = request.Str("restartAccountSid");
            if (!SignedOutDesktop.IsLogonUi((int)InteractiveProcessLauncher.ActiveConsoleSessionId, process.SessionId,
                    process.MainModule?.FileName) || SignIn.Tile(sid, sid.Length, pin.GetBoolean() ? 1 : 0) != 1 ||
                process.HasExited || !DesktopCapture.OnSignInDesktop ||
                GetWindowThreadProcessId(GetForegroundWindow(), out var current) == 0 || current != foreground)
                return ("", false);
#else
            if (!string.Equals(process.MainModule?.FileName, Path.Combine(Environment.SystemDirectory, "LogonUI.exe"), StringComparison.OrdinalIgnoreCase)) return ("", false);
            using var logon = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\Windows\CurrentVersion\Authentication\LogonUI");
            using var tiles = logon?.OpenSubKey("UserTile");
            string sid = request.Str("restartAccountSid");
            if (!MatchesRestartSignInTile(sid, logon?.GetValue("SelectedUserSID") as string, tiles?.GetValue(sid) as string, pin.GetBoolean()))
                return ("", false);
#endif
            return (Safety.Hash($"{process.Id}/{process.StartTime.ToUniversalTime().Ticks}/{string.Join(".", field.GetRuntimeId())}"), false);
        }
        catch (Exception ex) when (ex is ElementNotAvailableException or InvalidOperationException or Win32Exception or COMException or ArgumentException or IOException or UnauthorizedAccessException)
        { return ("", false); }
    }

    // The local viewer must never direct its sign-in actions to an elevation prompt.
    private static bool ViewerLogonReady(JsonElement action)
    {
        if (!UnattendedSupport.IsWorker || UnattendedSupport.IsPresence || UnattendedSupport.DesktopPending ||
            !DesktopCapture.OnSignInDesktop) return false;
        var window = GetForegroundWindow();
        if (window == 0 || GetWindowThreadProcessId(window, out var pid) == 0) return false;
        using var owner = Process.GetProcessById((int)pid);
        if (!SignedOutDesktop.IsLogonUi((int)InteractiveProcessLauncher.ActiveConsoleSessionId, owner.SessionId,
            owner.MainModule?.FileName)) return false;
        bool literal = action.Str("kind") == "text";
        if (literal && (action.Str("text") is not { Length: 1 } text || !char.IsAsciiDigit(text[0]))) return false;
        if (literal || action.Str("kind") == "keyDown" && action.Int("virtualKey") is >= 48 and <= 57)
        {
            var field = AutomationElement.FocusedElement;
            if (field == null || field.Current.ProcessId != pid || !field.Current.IsPassword ||
                !field.Current.IsEnabled || !field.Current.HasKeyboardFocus) return false;
        }
        return !owner.HasExited && GetForegroundWindow() == window && DesktopCapture.OnSignInDesktop;
    }

    private const string Blocked = "Windows blocked input. Check that the support helper is ready for elevated windows; unlock or handle secure desktop prompts locally.";
    internal static readonly UIntPtr InputTag = (UIntPtr)0x52444247;
#if !RD_NATIVE_DESKTOP
    private static void Input(params INPUT[] input) { for (int i = 0; i < input.Length; i++) { if (input[i].type == 1) input[i].data.key.extra = InputTag; else input[i].data.mouse.extra = InputTag; } if (SendInput((uint)input.Length, input, Marshal.SizeOf<INPUT>()) != input.Length) throw new InputBlockedException(Blocked); }
    public static object Windows(int pid) => AutomationElement.RootElement.FindAll(TreeScope.Children, pid > 0 ? new PropertyCondition(AutomationElement.ProcessIdProperty, pid) : Condition.TrueCondition).Cast<AutomationElement>().Take(100).Select(x => new { pid = x.Current.ProcessId, name = x.Current.Name, handle = x.Current.NativeWindowHandle }).ToArray();
    public static object Inspect(int pid)
    {
        using var process = Process.GetProcessById(pid); var root = AutomationElement.FromHandle(process.MainWindowHandle);
        return root.FindAll(TreeScope.Descendants, Condition.TrueCondition).Cast<AutomationElement>().Take(250).Select(x => new { automationId = x.Current.AutomationId, name = x.Current.IsPassword ? "<password>" : x.Current.Name, type = x.Current.ControlType.ProgrammaticName, enabled = x.Current.IsEnabled, bounds = new { x = x.Current.BoundingRectangle.X, y = x.Current.BoundingRectangle.Y, width = x.Current.BoundingRectangle.Width, height = x.Current.BoundingRectangle.Height } }).ToArray();
    }
    public static void Click(int pid, string id, string name)
    {
        var root = AutomationElement.FromHandle(Focus(pid));
        if (string.IsNullOrWhiteSpace(id) && string.IsNullOrWhiteSpace(name)) throw new ArgumentException("automationId or name is required.");
        var matches = root.FindAll(TreeScope.Descendants, new PropertyCondition(!string.IsNullOrEmpty(id) ? AutomationElement.AutomationIdProperty : AutomationElement.NameProperty, !string.IsNullOrEmpty(id) ? id : name));
        if (matches.Count != 1) throw new InvalidOperationException($"Expected one control; found {matches.Count}. Inspect the window.");
        var element = matches[0];
        if (element.TryGetCurrentPattern(InvokePattern.Pattern, out var invoke)) ((InvokePattern)invoke).Invoke();
        else { element.SetFocus(); var point = element.GetClickablePoint(); Mouse(pid, (int)point.X, (int)point.Y); }
    }
#endif
    public static void TypeText(int pid, string text)
    {
        if (text.Length > 8192) throw new ArgumentException("Text exceeds 8192 characters."); Focus(pid);
#if RD_NATIVE_DESKTOP
        if (text.Length != 0) SendText(text);
#else
        foreach (char c in text) Input(new INPUT { type = 1, data = new UNION { key = new KEY { scan = c, flags = 4 } } }, new INPUT { type = 1, data = new UNION { key = new KEY { scan = c, flags = 6 } } });
#endif
    }
    private static void TypeTextIntoFocusedControl(string text)
    {
        if (text.Length > 8192) throw new ArgumentException("Text exceeds 8192 characters.");
        if (text.Length == 0) return;
#if RD_NATIVE_DESKTOP
        SendText(text);
#else
        var inputs = new INPUT[checked(text.Length * 2)];
        int index = 0;
        foreach (char c in text)
        {
            inputs[index++] = new INPUT { type = 1, data = new UNION { key = new KEY { scan = c, flags = 4 } } };
            inputs[index++] = new INPUT { type = 1, data = new UNION { key = new KEY { scan = c, flags = 6 } } };
        }
        Input(inputs);
#endif
    }
    public static void Key(int pid, string chord)
    {
#if RD_NATIVE_DESKTOP
        if (InputApi.Chord(chord, chord.Length, 0) != 1)
            throw new ArgumentException("Use a key or modifier chord such as CTRL+A, ENTER or F5.");
        Focus(pid);
        RequireSent(InputApi.Chord(chord, chord.Length, 1));
#else
        var map = new Dictionary<string, ushort> { ["CTRL"] = 17, ["ALT"] = 18, ["SHIFT"] = 16, ["ENTER"] = 13, ["TAB"] = 9, ["ESCAPE"] = 27, ["BACKSPACE"] = 8, ["DELETE"] = 46, ["LEFT"] = 37, ["RIGHT"] = 39, ["UP"] = 38, ["DOWN"] = 40, ["SPACE"] = 32 };
        for (char c = 'A'; c <= 'Z'; c++) map[c.ToString()] = c;
        for (int i = 1; i <= 12; i++) map["F" + i] = (ushort)(111 + i);
        var parts = chord.ToUpperInvariant().Split('+');
        if (parts.Length is < 1 or > 4 || parts.Distinct().Count() != parts.Length || parts.Any(x => !map.ContainsKey(x)) || parts.SkipLast(1).Any(x => x is not ("CTRL" or "ALT" or "SHIFT")) || parts[^1] is "CTRL" or "ALT" or "SHIFT") throw new ArgumentException("Use a key or modifier chord such as CTRL+A, ENTER or F5.");
        Focus(pid); foreach (string p in parts) Input(new INPUT { type = 1, data = new UNION { key = new KEY { vk = map[p] } } });
        foreach (string p in parts.Reverse()) Input(new INPUT { type = 1, data = new UNION { key = new KEY { vk = map[p], flags = 2 } } });
#endif
    }
    public static void Mouse(int pid, int x, int y)
    {
        Focus(pid);
#if RD_NATIVE_DESKTOP
        var bounds = NativeCapture.DisplayAt(-1).Bounds;
#else
        var bounds = System.Windows.Forms.SystemInformation.VirtualScreen;
#endif
        if (!bounds.Contains(x, y)) throw new ArgumentException("Mouse coordinates are outside the virtual screen.");
#if RD_NATIVE_DESKTOP
        SendPointer(new(x, y), "click", "left", 0);
#else
        SetCursorPos(x, y); Input(new INPUT { data = new UNION { mouse = new MOUSE { flags = 2 } } }, new INPUT { data = new UNION { mouse = new MOUSE { flags = 4 } } });
#endif
    }
    private static readonly object InputLock = new();
#if !RD_NATIVE_DESKTOP
    private static readonly Dictionary<ushort, KEY> HeldKeys = new();
    private static readonly HashSet<string> HeldButtons = new();
    private static bool HasHeldInput => HeldKeys.Count > 0 || HeldButtons.Count > 0;
#else
    private static bool HasHeldInput => inputStarted && InputApi.Pending() != 0;
#endif
    private static long lastInput = Environment.TickCount64;
    private static readonly System.Threading.Timer InputWatchdog = new(_ => CheckInputWatchdog(), null, 1000, 1000);
    private static void CheckInputWatchdog()
    {
        if (SignedOutDesktop.NeedsDispatch)
        {
            try { SignedOutDesktop.Invoke(() => { CheckInputWatchdog(); return true; }); }
            catch { }
            return;
        }
        lock (InputLock)
            if ((HasHeldInput || SharedMouse.Dragging) && Environment.TickCount64 - lastInput > 3000) ReleaseAllInput();
    }
    private static void CheckPointer(JsonElement args, bool moving)
    {
#if RD_NATIVE_DESKTOP
        var (id, inside) = NativeCapture.CheckPoint(moving ? args.Int("x") : 0, moving ? args.Int("y") : 0);
#else
        var id = DesktopCapture.LayoutId();
        bool inside = !moving || System.Windows.Forms.Screen.AllScreens.Any(s => s.Bounds.Contains(args.Int("x"), args.Int("y")));
#endif
        if (args.Str("layoutId") != id) { ReleaseAllInput(); throw new InvalidOperationException("Display geometry changed. Refresh the screen before sending input."); }
        if (moving && !inside) throw new ArgumentException("Pointer is outside all displays.");
    }

    internal static object HandleSharedInput(JsonElement a)
    {
        if (SignedOutDesktop.NeedsDispatch) return SignedOutDesktop.Invoke(() => HandleSharedInput(a));
        string kind = a.Str("kind");
        if (SignedOutDesktop.IsPrivileged)
        {
            // The sign-in desktop has one Windows pointer and no user overlays.
            if (kind is not ("pointer" or "pointerLeave")) HandleInput(a);
            var pointer = SignedOutDesktop.Pointer();
            return new SharedPointerReply(true, true, new(pointer.X, pointer.Y, CursorUserName.Current, true, 0, 0));
        }
        if (kind is "pointer" or "pointerLeave" || a.TryGetProperty("sharedPointer", out var shared) && shared.ValueKind == JsonValueKind.True && kind is "move" or "down" or "up" or "click" or "wheel")
        {
            lock (InputLock)
            {
                DesktopCapture.RequireDesktop();
                bool moving = kind is not ("pointer" or "pointerLeave");
                CheckPointer(a, moving);
                if (moving) lastInput = Environment.TickCount64;
                return SharedMouse.Apply(a);
            }
        }
        HandleInput(a); return new { sent = true };
    }

#if !RD_NATIVE_DESKTOP
    // Some tray helpers leave a few-pixel window in the foreground after sign-in.
    internal static bool IsFocusPlaceholder(Rectangle bounds, Point click) =>
        bounds.Width is > 0 and <= 4 && bounds.Height is > 0 and <= 4 && !bounds.Contains(click);

    internal static void RestoreDesktopFocusForClick(Point click)
    {
        var foreground = GetForegroundWindow();
        if (foreground == 0 || !GetWindowRect(foreground, out var r) ||
            !IsFocusPlaceholder(Rectangle.FromLTRB(r.Left, r.Top, r.Right, r.Bottom), click)) return;

        using var user = WindowsIdentity.GetCurrent();
        if (user.IsSystem || !user.IsAuthenticated || !DesktopCapture.UserDesktopIsActive) return;
        var shell = GetShellWindow();
        if (shell != 0 && shell != foreground && GetForegroundWindow() == foreground)
            SetForegroundWindow(shell); // Windows decides. Never synthesize a second click.
    }

    internal static void InjectPointer(Point point, string kind, string button, int delta)
    {
        var bounds = System.Windows.Forms.SystemInformation.VirtualScreen;
        var move = new INPUT { data = new UNION { mouse = new MOUSE { x = (int)((((long)point.X - bounds.Left) * 65536 + 32768) / bounds.Width), y = (int)((((long)point.Y - bounds.Top) * 65536 + 32768) / bounds.Height), flags = 0xC001 } } };
        if (kind == "move") { Input(move); return; }
        uint flags = (button, kind == "click" ? "down" : kind) switch { ("left", "down") => 2, ("left", "up") => 4, ("right", "down") => 8, ("right", "up") => 16, ("middle", "down") => 32, ("middle", "up") => 64, (_, "wheel") => 0x800, _ => throw new ArgumentException("Invalid mouse button.") };
        var action = new INPUT { data = new UNION { mouse = new MOUSE { flags = flags, data = unchecked((uint)Math.Clamp(delta, -1200, 1200)) } } };
        if (kind != "click") { Input(move, action); return; }
        // Keep both button transitions in one SendInput call, with no broker round trip between them.
        var up = action;
        up.data.mouse.flags = flags << 1;
        Input(move, action, up);
    }
#endif
    public static void HandleInput(JsonElement a)
    {
        lock (InputLock)
        {
            try { DesktopCapture.RequireDesktop(); }
            catch (InvalidOperationException ex) { throw new InputBlockedException(ex.Message); }
            lastInput = Environment.TickCount64;
            string kind = a.Str("kind");
            if (kind == "release") { ReleaseAllInput(requireSuccess: true); return; }
            if (kind == "keepAlive") return;
            if (a.TryGetProperty("viewerLogon", out var logon) && logon.ValueKind == JsonValueKind.True &&
                kind is not ("keyUp" or "up") && !ViewerLogonReady(a))
                throw new InputBlockedException("Windows sign-in focus could not be verified.");
            if (kind == "revealRestartSignIn")
            {
                if (!RestartSignInStatus(a).LockScreen) throw new InputBlockedException("The Windows lock screen changed.");
                PressSignInKey(32);
                return;
            }
            if (a.TryGetProperty("focusedPasswordField", out var expected) &&
                (expected.ValueKind != JsonValueKind.String || !PairingExchange.ValidHash(expected.GetString()) ||
                 !Safety.Equal(expected.GetString()!, RestartSignInStatus(a).Field)))
                throw new InputBlockedException("The selected Windows sign-in field changed.");
            if (kind == "submitRestartSignIn" && expected.ValueKind == JsonValueKind.String) { PressSignInKey(13); return; }
            if (kind == "secureAttention") throw new InputBlockedException("Ctrl+Alt+Del requires the current Remote Debugger support service on the remote Windows device.");
            if (kind == "text") { TypeTextIntoFocusedControl(a.Str("text")); return; }
            if (kind is "move" or "down" or "up" or "wheel")
            {
                CheckPointer(a, true);
                int x = a.Int("x"), y = a.Int("y");
#if RD_NATIVE_DESKTOP
                SendPointer(new(x, y), kind, a.Str("button", "left"), kind == "wheel" ? a.Int("delta") : 0);
                return;
#else
                SetCursorPos(x, y);
                if (kind == "move") return;
                string button = a.Str("button", "left"); uint flags = (button, kind) switch { ("left", "down") => 2, ("left", "up") => 4, ("right", "down") => 8, ("right", "up") => 16, ("middle", "down") => 32, ("middle", "up") => 64, (_, "wheel") => 0x0800, _ => throw new ArgumentException("Invalid mouse button.") };
                Input(new INPUT { data = new UNION { mouse = new MOUSE { flags = flags, data = kind == "wheel" ? unchecked((uint)Math.Clamp(a.Int("delta"), -1200, 1200)) : 0 } } });
                if (kind == "down") HeldButtons.Add(button); if (kind == "up") HeldButtons.Remove(button); return;
#endif
            }
            if (kind is "keyDown" or "keyUp")
            {
#if RD_NATIVE_DESKTOP
                SendKey(a, kind == "keyUp");
                return;
#else
                int vk = a.Int("virtualKey"); if (vk is < 8 or > 254) throw new ArgumentException("Invalid virtual key.");
                int scan = a.Int("scanCode"); if (scan is < 0 or > 255) throw new ArgumentException("Invalid scan code.");
                bool extended = a.TryGetProperty("extended", out var ext) ? ext.GetBoolean() : IsExtendedKey(vk);
                var key = new KEY { vk = (ushort)vk, scan = (ushort)scan, flags = KeyboardFlags(kind == "keyUp", scan, extended), extra = InputTag };
                Input(new INPUT { type = 1, data = new UNION { key = key } });
                if (kind == "keyDown") HeldKeys[(ushort)vk] = key; else HeldKeys.Remove((ushort)vk); return;
#endif
            }
            throw new ArgumentException("Unknown input kind.");
        }
    }
    internal static void PressClockSpace() => PressSignInKey(32);
#if RD_NATIVE_DESKTOP
    private static void PressSignInKey(ushort key) => RequireSent(InputApi.Press(key));
#else
    private static void PressSignInKey(ushort key) => Input(
        new INPUT { type = 1, data = new UNION { key = new KEY { vk = key } } },
        new INPUT { type = 1, data = new UNION { key = new KEY { vk = key, flags = 2 } } });
#endif
    public static void ReleaseAllInput(bool requireSuccess = false)
    {
        if (SignedOutDesktop.NeedsDispatch)
        {
            try { SignedOutDesktop.Invoke(() => { ReleaseAllInput(requireSuccess); return true; }); }
            catch when (!requireSuccess) { }
            return;
        }
        lock (InputLock)
        {
#if RD_NATIVE_DESKTOP
            ReleasePending(requireSuccess);
#else
            SharedMouse.Release();
            foreach (var entry in HeldKeys.ToArray())
            {
                var key = entry.Value; key.flags |= 2;
                if (SendInput(1, [new INPUT { type = 1, data = new UNION { key = key } }], Marshal.SizeOf<INPUT>()) == 1) HeldKeys.Remove(entry.Key);
            }
            foreach (string button in HeldButtons.ToArray())
                if (SendInput(1, [new INPUT { data = new UNION { mouse = new MOUSE { flags = button == "left" ? 4u : button == "right" ? 16u : 64u } } }], Marshal.SizeOf<INPUT>()) == 1) HeldButtons.Remove(button);
            if (requireSuccess && (HeldKeys.Count > 0 || HeldButtons.Count > 0)) throw new InputBlockedException("Windows has not released held input; return to the interactive desktop.");
#endif
        }
    }
    internal static bool IsExtendedKey(int vk) => vk is >= 0x21 and <= 0x28 or 0x2C or 0x2D or 0x2E or 0x5B or 0x5C or 0x5D or 0x6F or 0x90 or 0xA3 or 0xA5;
    internal static uint KeyboardFlags(bool up, int scanCode, bool extended) => (up ? 2u : 0u) | (scanCode != 0 ? 8u : 0u) | (extended ? 1u : 0u);
    [DllImport("kernel32.dll", SetLastError = true)] private static extern bool DebugActiveProcess(uint pid);
    [DllImport("kernel32.dll", SetLastError = true)] private static extern bool DebugActiveProcessStop(uint pid);
    [DllImport("kernel32.dll")] private static extern bool DebugSetProcessKillOnExit(bool value);
    [DllImport("kernel32.dll", SetLastError = true)] private static extern bool WaitForDebugEvent(IntPtr debugEvent, uint milliseconds);
    [DllImport("kernel32.dll")] private static extern bool ContinueDebugEvent(uint pid, uint tid, uint status);
    [DllImport("kernel32.dll", SetLastError = true)] private static extern bool DebugBreakProcess(IntPtr process);
    [DllImport("kernel32.dll")] private static extern bool CloseHandle(IntPtr handle);
    [DllImport("dbghelp.dll", SetLastError = true)] private static extern bool MiniDumpWriteDump(IntPtr process, uint pid, Microsoft.Win32.SafeHandles.SafeFileHandle file, uint flags, IntPtr exception, IntPtr user, IntPtr callback);
    public static object Debug(int pid, int seconds, CancellationToken ct)
    {
        if (pid == Environment.ProcessId) throw new ArgumentException("Cannot debug the agent itself.");
        if (!DebugActiveProcess((uint)pid)) throw new Win32Exception(Marshal.GetLastWin32Error());
        DebugSetProcessKillOnExit(false); var events = new List<object>(); bool breakpoint = false; bool detached;
        IntPtr buffer = Marshal.AllocHGlobal(176);
        try
        {
            using var p = Process.GetProcessById(pid); if (!DebugBreakProcess(p.Handle)) throw new Win32Exception(Marshal.GetLastWin32Error());
            var deadline = Stopwatch.StartNew();
            while (deadline.Elapsed.TotalSeconds < seconds)
            {
                ct.ThrowIfCancellationRequested(); if (!WaitForDebugEvent(buffer, 100)) continue;
                uint kind = (uint)Marshal.ReadInt32(buffer), process = (uint)Marshal.ReadInt32(buffer, 4), thread = (uint)Marshal.ReadInt32(buffer, 8);
                uint exceptionCode = kind == 1 ? (uint)Marshal.ReadInt32(buffer, 16) : 0;
                if (kind == 1 && exceptionCode == 0x80000003) breakpoint = true;
                events.Add(new { kind, process, thread, exceptionCode = exceptionCode.ToString("X8") });
                if (kind is 3 or 6) { IntPtr file = Marshal.ReadIntPtr(buffer, 16); if (file != IntPtr.Zero) CloseHandle(file); }
                // Windows owns the process/thread event handles until their exit event is continued.
                if (!ContinueDebugEvent(process, thread, kind == 1 && exceptionCode != 0x80000003 ? 0x80010001u : 0x00010002u)) throw new Win32Exception(Marshal.GetLastWin32Error());
                if (kind == 5) break;
            }
        }
        finally { detached = DebugActiveProcessStop((uint)pid); Marshal.FreeHGlobal(buffer); }
        return new { attached = true, breakpointObserved = breakpoint, detached, events };
    }
    public static void Dump(int pid, string path)
    {
        using var p = Process.GetProcessById(pid); using var file = File.Create(path);
        if (!MiniDumpWriteDump(p.Handle, (uint)pid, file.SafeFileHandle, 0x00001000, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero)) throw new Win32Exception(Marshal.GetLastWin32Error());
    }
}
