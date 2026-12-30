#if RD_NATIVE_DESKTOP
using System.Diagnostics;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// One Rust scheduler per sender. The host supplies elapsed time, the wake and cancellation.
internal sealed class NativePacing
{
    [StructLayout(LayoutKind.Sequential)]
    private struct Schedule
    {
        private double averageMs, intervalMs, interactiveMs;
        internal int Rate;
        private int recovery;
        internal long InteractiveUntil;
        internal int Retries;
        private int unchanged;
    }

    private enum Event { Initialize, Input, Frame, Unchanged, Reset }
    private enum Kind { Delay, Interrupt, Idle, Retry }
    [StructLayout(LayoutKind.Sequential)]
    private struct Wait { internal double Milliseconds; internal Kind Kind; }
    private delegate void PlanFn(ref Schedule state, out Wait wait, Event action, int fps, int flags, long now, double work, double copy);
    private delegate int FallbackFn(double encodeMs, int fps, ref int slowFrames);
    private static readonly PlanFn Plan = NativeFrames.Export<PlanFn>("rd_stream_wait");
    private static readonly FallbackFn Fallback = NativeFrames.Export<FallbackFn>("rd_frame_fallback");
    private readonly int maximum;
    private Schedule schedule;

    internal NativePacing(int requested)
    {
        maximum = Math.Clamp(requested, 1, RemoteDebugger.Core.StreamPolicy.MaximumFps);
        Step(Event.Initialize);
    }

    internal int FramesPerSecond => schedule.Rate;
    internal long InteractiveUntil => schedule.InteractiveUntil;
    internal bool WaitForRepaint(bool gpu) => schedule.Retries > 0 || gpu && Environment.TickCount64 < InteractiveUntil;
    internal void ResetIdle() => Step(Event.Reset);

    private Wait Step(Event action, int flags = 0, double work = 0, double copy = 0)
    {
        Plan(ref schedule, out var wait, action, maximum, flags, Environment.TickCount64, work, copy);
        return wait;
    }

    internal async Task WaitAsync(Stopwatch started, SemaphoreSlim wake, bool sent, bool gpu, bool burst, bool regionInput,
        double copyMs, TimeSpan? repaint, CancellationToken ct)
    {
        int flags = (gpu ? 1 : 0) | (burst ? 2 : 0) | (regionInput ? 4 : 0) | (wake.CurrentCount > 0 ? 8 : 0);
        if (repaint != null)
        {
            if (await wake.WaitAsync(repaint.Value, ct)) Step(Event.Input, flags);
            return;
        }
        var wait = Step(sent ? Event.Frame : Event.Unchanged, flags, started.Elapsed.TotalMilliseconds, copyMs);
        if (wait.Kind == Kind.Retry)
        {
            if (wait.Milliseconds > 0) await wake.WaitAsync(TimeSpan.FromMilliseconds(wait.Milliseconds), ct);
            return;
        }
        if (wait.Kind is Kind.Interrupt or Kind.Idle)
        {
            if (!await wake.WaitAsync(TimeSpan.FromMilliseconds(wait.Milliseconds), ct)) return;
            wait = Step(Event.Input, flags, started.Elapsed.TotalMilliseconds);
            if (!sent) return;
        }
        if (wait.Milliseconds > 0) await Task.Delay(TimeSpan.FromMilliseconds(wait.Milliseconds), ct);
    }

    internal static bool ShouldFallbackToJpeg(double encodeMs, int fps, ref int slowFrames) =>
        Fallback(encodeMs, fps, ref slowFrames) != 0;
}
#endif
