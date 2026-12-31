#if RD_NATIVE_DESKTOP
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativeViewer
{
    private delegate int Plan(int route, int flags, int fps, int monitor, int seconds, out Metadata result,
        [System.Runtime.InteropServices.Out] byte[] output);
    private delegate int Ack(int android, int route, byte kind);
    internal delegate int Project(int left, int top, int width, int height, int viewWidth, int viewHeight,
        int x, int y, out float screenX, out float screenY);
    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    internal struct MouseMove { private long time; private int x, y, valid; }
    internal delegate int Forward(ref MouseMove state, int x, int y, long now);
    internal static readonly Project Cursor = NativeFrames.Export<Project>("rd_viewer_cursor");
    internal static readonly Forward Move = NativeFrames.Export<Forward>("rd_viewer_move");
    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    private struct Metadata { public int Seconds, Flags; }
    private static readonly Plan Negotiate = NativeFrames.Export<Plan>("rd_viewer_request");
    private static readonly Ack Early = NativeFrames.Export<Ack>("rd_viewer_ack");
    private static int Route(string label) => label switch { "Direct LAN" => 1, "Direct WAN" => 2, "Relay" => 3, _ => 0 };

    internal static bool Acknowledge(bool android, string label, StreamPacket packet) =>
        packet.Sequence >= 0 && packet.Payload.Length != 0 && Early(android ? 1 : 0, Route(label), (byte)packet.Kind) == 1;

    internal static (JsonElement Args, int Seconds, bool Windows, bool Follow, bool Interactive) Request(
        string route, bool android, bool follows, bool pause, bool economy, bool h264, int fps, int monitor, int seconds)
    {
        int flags = (android ? 1 : 0) | (follows ? 2 : 0) | (pause ? 4 : 0) | (economy ? 8 : 0) | (h264 ? 16 : 0);
        byte[] output = new byte[512];
        int n = Negotiate(Route(route), flags, fps, monitor, seconds, out var result, output);
        if (n <= 0 || n > output.Length) throw new InvalidDataException("Invalid viewer negotiation.");
        return (JsonSerializer.Deserialize<JsonElement>(output.AsSpan(0, n)), result.Seconds,
            (result.Flags & 1) != 0, (result.Flags & 2) != 0, (result.Flags & 4) != 0);
    }
}
#endif
