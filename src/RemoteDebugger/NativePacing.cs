#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// Keep the clock and wake on this side of the synchronous frame-prep ABI.
// The state belongs to one sender. A new instance resets it on input.
internal sealed class NativePacing
{
    [StructLayout(LayoutKind.Sequential)]
    private struct Cadence
    {
        public double AverageMs, IntervalMs, InteractiveMs;
        public int Rate, Recovery;
    }

    private delegate void ObserveFn(ref Cadence state, int requested, double workMs);
    private delegate int IdleFn(int unchanged, int requested, int paced);
    private delegate int FallbackFn(double encodeMs, int fps, ref int slowFrames);
    private static readonly ObserveFn Update = NativeFrames.Export<ObserveFn>("rd_frame_observe");
    private static readonly IdleFn Idle = NativeFrames.Export<IdleFn>("rd_frame_idle_ms");
    private static readonly FallbackFn Fallback = NativeFrames.Export<FallbackFn>("rd_frame_fallback");
    private readonly int maximum;
    private Cadence cadence;

    internal NativePacing(int requested)
    {
        maximum = requested;
        Update(ref cadence, maximum, 0);
    }

    internal int FramesPerSecond => cadence.Rate;
    internal void Observe(TimeSpan work) => Update(ref cadence, maximum, work.TotalMilliseconds);
    internal TimeSpan DelayAfter(TimeSpan work, bool interactive) =>
        TimeSpan.FromMilliseconds(Math.Max(0, (interactive ? cadence.InteractiveMs : cadence.IntervalMs) - work.TotalMilliseconds));

    internal static async Task<int> WaitForChangeAsync(SemaphoreSlim wake, int unchanged, int requested, int paced, CancellationToken ct) =>
        await wake.WaitAsync(Idle(unchanged, requested, paced), ct) ? 0 : unchanged + 1;

    internal static bool ShouldFallbackToJpeg(double encodeMs, int fps, ref int slowFrames) =>
        Fallback(encodeMs, fps, ref slowFrames) != 0;
}
#endif
