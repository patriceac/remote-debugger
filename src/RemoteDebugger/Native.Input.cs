#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public static partial class Native
{
    // The watchdog also runs in host processes that never open the input module.
    private static bool inputStarted;

    [Flags]
    internal enum Gesture { Applied = 1, Send = 2, Focus = 4, Restore = 8, Hold = 16, Release = 32 }
    private static int PointerKind(string kind) => kind switch
    {
        "move" => 0, "down" => 1, "up" => 2, "click" => 3, "wheel" => 4, _ => -1
    };
    private static int ButtonId(string button) => button switch { "left" => 1, "right" => 2, "middle" => 3, _ => 0 };
    internal static Gesture PlanGesture(string kind, string button, int local, int remote, bool pressed) =>
        InputApi.GesturePlan(PointerKind(kind), ButtonId(button), local, remote, pressed ? 1 : 0);

    private static class InputApi
    {
        internal delegate int KeyFn(int vk, int scan, int extended, int up);
        internal delegate int TextFn([MarshalAs(UnmanagedType.LPWStr)] string text, int length);
        internal delegate int ChordFn([MarshalAs(UnmanagedType.LPWStr)] string chord, int length, int send);
        internal delegate int PressFn(int vk);
        internal delegate int PointerFn(int kind, int button, int delta, int x, int y, int shared);
        internal delegate int LedgerFn();
        internal delegate Gesture GestureFn(int kind, int button, int local, int remote, int pressed);
        internal static readonly KeyFn Key = NativeFrames.Export<KeyFn>("rd_input_send_key");
        internal static readonly TextFn Text = NativeFrames.Export<TextFn>("rd_input_send_text");
        internal static readonly ChordFn Chord = NativeFrames.Export<ChordFn>("rd_input_chord");
        internal static readonly PressFn Press = NativeFrames.Export<PressFn>("rd_input_press");
        internal static readonly PointerFn Pointer = NativeFrames.Export<PointerFn>("rd_input_send_pointer");
        internal static readonly LedgerFn Pending = NativeFrames.Export<LedgerFn>("rd_input_pending");
        internal static readonly LedgerFn Release = NativeFrames.Export<LedgerFn>("rd_input_release");
        internal static readonly GestureFn GesturePlan = NativeFrames.Export<GestureFn>("rd_input_gesture");
    }

    private static void RequireSent(int result)
    {
        if (result != 1) throw new InputBlockedException(Blocked);
    }

    private static void SendText(string text) => RequireSent(InputApi.Text(text, text.Length));

    private static void SendKey(JsonElement a, bool up)
    {
        int extended = a.TryGetProperty("extended", out var ext) ? ext.GetBoolean() ? 1 : 0 : -1;
        inputStarted = true;
        int result = InputApi.Key(a.Int("virtualKey"), a.Int("scanCode"), extended, up ? 1 : 0);
        if (result < 0) throw new ArgumentException(result == -2 ? "Invalid scan code." : "Invalid virtual key.");
        RequireSent(result);
    }

    private static void SendPointer(Point point, string kind, string button, int delta, bool shared)
    {
        if (!shared) inputStarted = true;
        int result = InputApi.Pointer(PointerKind(kind), ButtonId(button), delta, point.X, point.Y, shared ? 1 : 0);
        if (result < 0) throw new ArgumentException("Invalid mouse button.");
        RequireSent(result);
    }

    private static void ReleasePending(bool requireSuccess)
    {
        if (inputStarted && InputApi.Release() != 1 && requireSuccess)
            throw new InputBlockedException("Windows has not released held input; return to the interactive desktop.");
    }
}
#endif
