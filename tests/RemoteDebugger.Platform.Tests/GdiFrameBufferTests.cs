using System.Drawing;
using RemoteDebugger;
using Xunit;

public sealed class GdiFrameBufferTests
{
    [Fact]
    public void ABlackLockFrameIsNotCountedAsTheWindowsPicture()
    {
        using var bitmap = new Bitmap(160, 100);
        Assert.False(MainForm.HasSignInPaint(bitmap));
        bitmap.SetPixel(80, 50, Color.White);
        Assert.True(MainForm.HasSignInPaint(bitmap));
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
