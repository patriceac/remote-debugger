using RemoteDebugger;
using Xunit;

public sealed class SignInPreviewTests
{
    [Fact]
    public void OrdinaryProcessesCannotCreateASignInReader() =>
        Assert.Throws<InputBlockedException>(() => new SignedOutDesktop.Reader());

    [Fact]
    public void OnlyAnImmediateLockOfTheSameUserConsoleCanDeferMonitorPower()
    {
        Assert.True(AgentServer.FreshLock(false, 2, 2, 55));
        Assert.False(AgentServer.FreshLock(false, 2, 2, null));
        Assert.False(AgentServer.FreshLock(false, 2, 2, 1000));
        Assert.False(AgentServer.FreshLock(true, 2, 2, 55));
        Assert.False(AgentServer.FreshLock(false, 2, 3, 55));
    }

    [Fact]
    public void FirstJpegOnlyHalvesExactPixelPairsWithinTheRequestedWidth()
    {
        Assert.Equal(1280, DesktopStreamSender.PreviewWidth(2560, 1600, 1920));
        Assert.Equal(960, DesktopStreamSender.PreviewWidth(1920, 1080, 1920));
        Assert.Equal(0, DesktopStreamSender.PreviewWidth(2560, 1599, 1920));
        Assert.Equal(0, DesktopStreamSender.PreviewWidth(3840, 2160, 1280));
        Assert.Equal(0, DesktopStreamSender.PreviewWidth(1280, 800, 1920));
    }

    [Fact]
    public void BlackPreviewChargesForCaptureWorkAndStopsOnPaintOrDeadline()
    {
        var delay = DesktopStreamSender.SignInRepaintDelay(true, 0, TimeSpan.FromMilliseconds(10));
        Assert.InRange(delay!.Value.TotalMilliseconds, 6.6, 6.7);
        Assert.Equal(TimeSpan.Zero, DesktopStreamSender.SignInRepaintDelay(true, 2999, TimeSpan.FromMilliseconds(25)));
        Assert.Null(DesktopStreamSender.SignInRepaintDelay(true, 3000, TimeSpan.Zero));
        Assert.Null(DesktopStreamSender.SignInRepaintDelay(false, 50, TimeSpan.Zero));
    }
}
