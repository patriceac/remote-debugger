#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public static partial class Native
{
    // Serialized by InputLock. The shared cursor has its own message thread
    // and owns its drag buttons separately from this ordinary input ledger.
    [StructLayout(LayoutKind.Sequential)]
    private unsafe struct HeldInput
    {
        internal int Count;
        private fixed uint presses[250];
    }
    private static HeldInput held;

    [Flags]
    internal enum Gesture { Applied = 1, Send = 2, Focus = 4, Restore = 8, Hold = 16, Release = 32 }
    private static int PointerKind(string kind) => kind switch
    {
        "move" => 0, "down" => 1, "up" => 2, "click" => 3, "wheel" => 4, _ => -1
    };
    private static int ButtonId(string button) => button switch { "left" => 1, "right" => 2, "middle" => 3, _ => 0 };
    internal static Gesture PlanGesture(string kind, string button, int local, int remote, bool pressed) =>
        InputApi.GesturePlan(PointerKind(kind), ButtonId(button), local, remote, pressed ? 1 : 0);

    private static unsafe class InputApi
    {
        internal delegate int KeyFn(int vk, int scan, int extended, int up, out INPUT result);
        internal delegate int TextFn(char* text, int length, INPUT* result);
        internal delegate int PointerFn(int kind, int button, int delta, int x, int y, in Rectangle bounds, INPUT* result);
        internal delegate void RecordFn(ref HeldInput state, in INPUT item);
        internal delegate int ReleasesFn(in HeldInput state, INPUT* result);
        internal delegate Gesture GestureFn(int kind, int button, int local, int remote, int pressed);
        internal static readonly KeyFn Key = NativeFrames.Export<KeyFn>("rd_input_key");
        internal static readonly TextFn Text = NativeFrames.Export<TextFn>("rd_input_text");
        internal static readonly PointerFn Pointer = NativeFrames.Export<PointerFn>("rd_input_pointer");
        internal static readonly RecordFn Record = NativeFrames.Export<RecordFn>("rd_input_record");
        internal static readonly ReleasesFn Releases = NativeFrames.Export<ReleasesFn>("rd_input_releases");
        internal static readonly GestureFn GesturePlan = NativeFrames.Export<GestureFn>("rd_input_gesture");
    }

    private static unsafe void SendText(string text)
    {
        var inputs = new INPUT[checked(text.Length * 2)];
        fixed (char* source = text)
        fixed (INPUT* target = inputs)
            if (InputApi.Text(source, text.Length, target) != 1) throw new ArgumentException("Invalid input text.");
        Input(inputs);
    }

    private static void SendKey(JsonElement a, bool up)
    {
        int extended = a.TryGetProperty("extended", out var ext) ? ext.GetBoolean() ? 1 : 0 : -1;
        int result = InputApi.Key(a.Int("virtualKey"), a.Int("scanCode"), extended, up ? 1 : 0, out var item);
        if (result != 1) throw new ArgumentException(result == -2 ? "Invalid scan code." : "Invalid virtual key.");
        Input(item);
        InputApi.Record(ref held, item);
    }

    private static unsafe void SendPointer(Point point, string kind, string button, int delta, bool shared)
    {
        var bounds = shared ? System.Windows.Forms.SystemInformation.VirtualScreen : Rectangle.Empty;
        if (shared && (bounds.Width <= 0 || bounds.Height <= 0)) throw new InputBlockedException("Display geometry unavailable.");
        INPUT* items = stackalloc INPUT[3];
        new Span<INPUT>(items, 3).Clear();
        int n = InputApi.Pointer(PointerKind(kind), ButtonId(button), delta, point.X, point.Y, bounds, items);
        if (n is < 1 or > 3) throw new ArgumentException("Invalid mouse button.");
        if (Dispatch((uint)n, items, sizeof(INPUT)) != n) throw new InputBlockedException(Blocked);
        if (!shared) InputApi.Record(ref held, items[0]);
    }

    [DllImport("user32.dll", EntryPoint = "SendInput", SetLastError = true)]
    private static extern unsafe uint Dispatch(uint count, INPUT* events, int size);
    private static unsafe void ReleasePending(bool requireSuccess)
    {
        if (held.Count == 0) return;
        INPUT* pending = stackalloc INPUT[250];
        new Span<INPUT>(pending, 250).Clear();
        int count = InputApi.Releases(held, pending);
        if (count is < 0 or > 250) throw new InvalidDataException("Invalid held input state.");
        for (int i = 0; i < count; i++)
            if (Dispatch(1, pending + i, sizeof(INPUT)) == 1) InputApi.Record(ref held, pending[i]);
        if (requireSuccess && held.Count != 0)
            throw new InputBlockedException("Windows has not released held input; return to the interactive desktop.");
    }
}
#endif
