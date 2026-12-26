using System.Drawing;
using RemoteDebugger;
using Xunit;

public sealed class GdiFrameBufferTests
{
    [Fact]
    public void HandoffCountsPaintedFramesOnceAndSeparatesBlackFromVisibleGaps()
    {
        var handoff = new MainForm.ViewerHandoff();
        using var bitmap = new Bitmap(160, 100);
        bitmap.SetPixel(80, 50, Color.White);
        Assert.Null(handoff.Painted(10, null));
        handoff.Queue(0, transition: true);
        handoff.Queue(0, transition: true); // Replaced before Paint.
        Assert.Null(handoff.Painted(60, bitmap));
        Assert.Null(handoff.Painted(150, bitmap)); // Window repainted the same image.
        bitmap.SetPixel(80, 50, Color.Black);
        handoff.Queue(7, transition: false);
        Assert.Null(handoff.Painted(240, bitmap));
        Assert.Null(handoff.Painted(275, null)); // Still black, not a new gap.
        bitmap.SetPixel(80, 50, Color.White);
        handoff.Queue(7, transition: false);
        Assert.Equal(new RemoteDebugger.Core.ViewerHandoffTiming(7, 1, 60, 240, 310, 180, 250, 70),
            handoff.Painted(310, bitmap));
    }

    [Fact]
    public void HoldingAWindowsPictureDoesNotHideTheFreshFrameGap()
    {
        var handoff = new MainForm.ViewerHandoff();
        using var bitmap = new Bitmap(160, 100);
        bitmap.SetPixel(80, 50, Color.White);
        handoff.Queue(0, transition: true);
        Assert.Null(handoff.Painted(80, bitmap));
        Assert.Null(handoff.Painted(420, bitmap));
        handoff.Queue(8, transition: false);
        Assert.Equal(new RemoteDebugger.Core.ViewerHandoffTiming(8, 1, 80, 460, 460, 380, 380, 0),
            handoff.Painted(460, bitmap));
    }

    [Theory]
    [InlineData(System.Drawing.Imaging.PixelFormat.Format32bppRgb)]
    [InlineData(System.Drawing.Imaging.PixelFormat.Format32bppArgb)]
    public void ABlackLockFrameIsNotCountedAsTheWindowsPicture(System.Drawing.Imaging.PixelFormat format)
    {
        using var bitmap = new Bitmap(163, 100, format);
        Assert.Equal(format, DesktopCapture.ReadFormat(bitmap));
        using (var graphics = Graphics.FromImage(bitmap)) graphics.Clear(Color.FromArgb(16, 16, 16));
        Assert.False(DesktopCapture.HasVisiblePixels(bitmap));
        bitmap.SetPixel(83, 53, Color.White); // A small glyph between the old grid points.
        Assert.True(DesktopCapture.HasVisiblePixels(bitmap));
        bitmap.SetPixel(83, 53, Color.Black);
        bitmap.SetPixel(162, 99, Color.FromArgb(0, 0, 17));
        Assert.True(DesktopCapture.HasVisiblePixels(bitmap));
    }

    [Fact]
    public void DesktopSwitchReleasesOnTheOwnerThreadWithoutEndingTheReader()
    {
        using var buffer = new GdiFrameBuffer();
        Exception? error = null;
        var other = new Thread(() => error = Record.Exception(buffer.Release));
        other.Start();
        other.Join();
        Assert.IsType<InvalidOperationException>(error);
        buffer.Release();
        Assert.Throws<ArgumentOutOfRangeException>(() => buffer.Capture(Rectangle.Empty));
    }

    [Fact]
    public void InvalidDimensionsAndDisposalAreCheckedBeforeAccessingTheScreen()
    {
        using var buffer = new GdiFrameBuffer();
        Assert.Throws<ArgumentOutOfRangeException>(() => buffer.Capture(Rectangle.Empty));
        Assert.Throws<OverflowException>(() => buffer.Capture(new Rectangle(0, 0, 65536, 65536)));
        buffer.Dispose();
        Assert.Throws<ObjectDisposedException>(() => buffer.Capture(Rectangle.Empty));
    }
}
