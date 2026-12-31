#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public static partial class Native
{
    // The watchdog also runs in host processes that never open the input module.
    private static bool inputStarted;

    private static int PointerKind(string kind) => kind switch
    {
        "move" => 0, "down" => 1, "up" => 2, "click" => 3, "wheel" => 4,
        "pointer" => 5, "pointerLeave" => 6, _ => -1
    };
    private static int ButtonId(string button) => button switch { "left" => 1, "right" => 2, "middle" => 3, _ => 0 };
    [StructLayout(LayoutKind.Sequential)]
    private struct PointerReply
    {
        public int X, Y;
        public long Activity, Click;
        public int Applied;
    }

    private static class SharedMouse
    {
        private static bool started;
        internal static bool Dragging => started && InputApi.Dragging() != 0;
        internal static SharedPointerReply Apply(JsonElement args)
        {
            string kind = args.Str("kind"), name = args.Str("pointerName");
            started = true;
            int result = InputApi.Shared(PointerKind(kind), ButtonId(args.Str("button", "left")),
                kind == "wheel" ? args.Int("delta") : 0, args.Int("x"), args.Int("y"), name, name.Length, out var reply);
            if (result < 0) throw new ArgumentException("Invalid mouse button.");
            RequireSent(result);
            return new(true, reply.Applied != 0, new(reply.X, reply.Y, CursorUserName.Current, true, reply.Activity, reply.Click));
        }
        internal static bool Release() => !started || InputApi.Shared(7, 0, 0, 0, 0, "", 0, out _) == 1;
    }

    private static class InputApi
    {
        internal delegate int KeyFn(int vk, int scan, int extended, int up);
        internal delegate int TextFn([MarshalAs(UnmanagedType.LPWStr)] string text, int length);
        internal delegate int ChordFn([MarshalAs(UnmanagedType.LPWStr)] string chord, int length, int send);
        internal delegate int PressFn(int vk);
        internal delegate int PointerFn(int kind, int button, int delta, int x, int y);
        internal delegate int FocusFn(int pid, nint window);
        internal delegate int SharedFn(int kind, int button, int delta, int x, int y,
            [MarshalAs(UnmanagedType.LPWStr)] string label, int length, out PointerReply reply);
        internal delegate int LedgerFn();
        internal static readonly KeyFn Key = NativeFrames.Export<KeyFn>("rd_input_send_key");
        internal static readonly TextFn Text = NativeFrames.Export<TextFn>("rd_input_send_text");
        internal static readonly ChordFn Chord = NativeFrames.Export<ChordFn>("rd_input_chord");
        internal static readonly PressFn Press = NativeFrames.Export<PressFn>("rd_input_press");
        internal static readonly PointerFn Pointer = NativeFrames.Export<PointerFn>("rd_input_send_pointer");
        internal static readonly LedgerFn Pending = NativeFrames.Export<LedgerFn>("rd_input_pending");
        internal static readonly LedgerFn Release = NativeFrames.Export<LedgerFn>("rd_input_release");
        internal static readonly FocusFn Focus = NativeFrames.Export<FocusFn>("rd_input_focus");
        internal static readonly SharedFn Shared = NativeFrames.Export<SharedFn>("rd_shared_pointer");
        internal static readonly LedgerFn Dragging = NativeFrames.Export<LedgerFn>("rd_shared_dragging");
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

    private static void SendPointer(Point point, string kind, string button, int delta)
    {
        inputStarted = true;
        int result = InputApi.Pointer(PointerKind(kind), ButtonId(button), delta, point.X, point.Y);
        if (result < 0) throw new ArgumentException("Invalid mouse button.");
        RequireSent(result);
    }

    private static void ReleasePending(bool requireSuccess)
    {
        // Always attempt both ledgers. A desktop transition can temporarily
        // refuse a release, which the watchdog retries on the user desktop.
        bool sharedReleased = SharedMouse.Release();
        bool released = !inputStarted || InputApi.Release() == 1;
        if (requireSuccess && (!sharedReleased || !released))
            throw new InputBlockedException("Windows has not released held input; return to the interactive desktop.");
    }
}
#endif
