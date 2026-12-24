using RemoteDebugger.Core;
using Xunit;

public sealed class StreamPolicyTests
{
    [Fact]
    public void LiveViewersCanOutlastFiveMinutesWithoutExtendingOtherRequests()
    {
        Assert.Equal(43200, StreamPolicy.StreamSeconds(43200, true));
        Assert.Equal(300, StreamPolicy.StreamSeconds(43200, false));
        Assert.Equal(30, StreamPolicy.StreamSeconds(30, true));
    }

    [Fact]
    public async Task InputClearsIdleBackoffEvenIfDesktopHasNotRepaintedYet()
    {
        using var wake = new SemaphoreSlim(1, 1);
        Assert.Equal(1000, StreamPolicy.IdleDelayMs(30, 5));
        int idle = await StreamPolicy.WaitForChangeAsync(wake, 30, 24, 5, CancellationToken.None);
        Assert.Equal(0, idle);
        Assert.Equal(0, wake.CurrentCount);
    }

    [Theory]
    [InlineData(0, 1)] [InlineData(1, 1)] [InlineData(3, 3)] [InlineData(5, 5)] [InlineData(15, 15)] [InlineData(30, 30)] [InlineData(60, 30)]
    public void StreamNeverExceedsUserRequestedCap(int requested, int expected) => Assert.Equal(expected, StreamPolicy.ClampFps(requested));

    [Fact]
    public void H264FallsBackOnlyAfterThreeSlowFrames()
    {
        Assert.False(StreamPolicy.ShouldFallbackToJpeg(StreamPolicy.H264SlowFrameCount - 1));
        Assert.True(StreamPolicy.ShouldFallbackToJpeg(StreamPolicy.H264SlowFrameCount));
        Assert.True(StreamPolicy.IsH264EncodeSlow(StreamPolicy.H264EncodeBudgetMs(5) + 1, 5));
        Assert.False(StreamPolicy.IsH264EncodeSlow(StreamPolicy.H264EncodeBudgetMs(5), 5));
    }

    [Fact]
    public void SlowWorkReducesCadenceAndFastWorkRecoversWithoutExceedingTheCap()
    {
        var pacing = new AdaptiveFrameRate(30);
        pacing.Observe(TimeSpan.FromMilliseconds(100));
        Assert.InRange(pacing.FramesPerSecond, 1, 10);
        // A single slow send must not cost hundreds of frames of reduced cadence.
        for (int i = 0; i < 20; i++) pacing.Observe(TimeSpan.FromMilliseconds(10));
        Assert.Equal(30, pacing.FramesPerSecond);
        Assert.True(pacing.DelayAfter(TimeSpan.FromMilliseconds(10)) > TimeSpan.Zero);
        Assert.Equal(TimeSpan.Zero, pacing.DelayAfter(TimeSpan.FromSeconds(1)));
    }

    [Theory]
    [InlineData(5)]
    [InlineData(16)]
    [InlineData(20)]
    public void InteractiveRefreshOnlyShortensTheWaitWhenThereIsHeadroom(int frameMs)
    {
        var pacing = new AdaptiveFrameRate(30);
        var work = TimeSpan.FromMilliseconds(20);
        pacing.Observe(TimeSpan.FromMilliseconds(frameMs));
        Assert.Equal(TimeSpan.Zero, pacing.DelayAfter(work, interactive: true));
        Assert.True(pacing.DelayAfter(work) > TimeSpan.Zero);
        pacing.Observe(TimeSpan.FromMilliseconds(100));
        Assert.Equal(pacing.DelayAfter(work), pacing.DelayAfter(work, interactive: true));
        var limited = new AdaptiveFrameRate(15);
        Assert.Equal(limited.DelayAfter(work), limited.DelayAfter(work, interactive: true));
    }

    [Fact]
    public void RelayEconomyRemainsBoundedEvenWhenTheMachineCouldRenderFaster()
    {
        var settings = StreamPolicy.ViewingSettings(true);
        var pacing = new AdaptiveFrameRate(settings.Fps);
        for (int i = 0; i < 100; i++) pacing.Observe(TimeSpan.FromMilliseconds(1));
        Assert.Equal(3, pacing.FramesPerSecond);
        Assert.Equal(1280, settings.MaxWidth);
    }
}
