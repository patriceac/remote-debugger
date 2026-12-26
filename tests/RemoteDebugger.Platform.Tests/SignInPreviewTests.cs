using RemoteDebugger;
using Xunit;

public sealed class SignInPreviewTests
{
    [Fact]
    public void OrdinaryProcessesCannotCreateASignInReader() =>
        Assert.Throws<InputBlockedException>(() => new SignedOutDesktop.Reader());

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
