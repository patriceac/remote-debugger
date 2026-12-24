namespace RemoteDebugger.Core;

public static class StreamPolicy
{
    public const int MaximumFps = 30;
    public const int InteractiveFps = 60;
    public const int LiveStreamSeconds = 12 * 3600;
    public const int H264SlowFrameCount = 3;
    public const double H264EncodeBudgetRatio = 0.75;
    public const double H264MinimumEncodeBudgetMs = 50;
    public static int ClampFps(int requested) => Math.Clamp(requested, 1, MaximumFps);
    public static int StreamSeconds(int requested, bool liveViewer) => Math.Clamp(requested, 1, liveViewer ? LiveStreamSeconds : 300);
    public static int IdleDelayMs(int unchangedFrames, int fps) =>
        Math.Min(1000, (1000 / ClampFps(fps)) * (1 << Math.Min(5, Math.Max(0, unchangedFrames) / 3)));
    public static async Task<int> WaitForChangeAsync(SemaphoreSlim wake, int unchanged, int requestedFps, int pacedFps, CancellationToken ct)
    {
        int delay = IdleDelayMs(unchanged + 1, unchanged < 2 ? requestedFps : pacedFps);
        return await wake.WaitAsync(delay, ct) ? 0 : unchanged + 1;
    }
    public static (int Fps, int MaxWidth, int Quality) ViewingSettings(bool relayEconomy) =>
        relayEconomy ? (3, 1280, 55) : (MaximumFps, 1920, 65);

    public static double H264EncodeBudgetMs(int fps) =>
        Math.Max(H264MinimumEncodeBudgetMs, 1000d / ClampFps(fps) * H264EncodeBudgetRatio);

    public static bool IsH264EncodeSlow(double encodeMs, int fps) => encodeMs > H264EncodeBudgetMs(fps);

    public static bool ShouldFallbackToJpeg(int consecutiveSlowFrames) => consecutiveSlowFrames >= H264SlowFrameCount;
}

/// <summary>Leave CPU/network headroom for input; recover gradually after pressure subsides.</summary>
public sealed class AdaptiveFrameRate(int maximumFps)
{
    private readonly int maximum = StreamPolicy.ClampFps(maximumFps);
    private double averageWorkMs;
    private bool lastFrameOnTime = true;
    private int recoveryFrames;
    public int FramesPerSecond { get; private set; } = StreamPolicy.ClampFps(maximumFps);

    public void Observe(TimeSpan captureEncodeAndSend)
    {
        double ms = captureEncodeAndSend.TotalMilliseconds;
        if (!double.IsFinite(ms) || ms <= 0) return;
        lastFrameOnTime = ms <= 1000d / StreamPolicy.MaximumFps;
        averageWorkMs = averageWorkMs == 0 ? ms : averageWorkMs * .8 + ms * .2;
        int sustainable = (int)Math.Clamp(Math.Floor(750 / averageWorkMs), 1, maximum);
        if (sustainable < FramesPerSecond)
        {
            FramesPerSecond = sustainable;
            recoveryFrames = 0;
        }
        else if (sustainable > FramesPerSecond && ++recoveryFrames >= 3)
        {
            // Close half the gap after three healthy frames. One slow send shouldn't cost seconds per step.
            FramesPerSecond += (sustainable - FramesPerSecond + 1) / 2;
            recoveryFrames = 0;
        }
        else if (sustainable == FramesPerSecond) recoveryFrames = 0;
    }

    public TimeSpan DelayAfter(TimeSpan work, bool interactive = false)
    {
        // A 20 ms encode can deliver 50 fps during the brief input burst. Don't pad it to 33 ms.
        int rate = interactive && FramesPerSecond == StreamPolicy.MaximumFps && lastFrameOnTime
            ? StreamPolicy.InteractiveFps : FramesPerSecond;
        return TimeSpan.FromMilliseconds(Math.Max(0, 1000d / rate - work.TotalMilliseconds));
    }
}
