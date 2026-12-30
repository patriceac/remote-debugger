using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class DesktopCaptureTests
{
    [Fact]
    public void FirstSharedFrameDefersGpuWithoutDroppingTheConsoleGuard()
    {
        using var buffer = new CaptureBuffer(allowPrivileged: false, deferGpu: true);
        var bitmap = buffer.Get(new Size(32, 32));
        Assert.NotNull(buffer.RequiredConsoleSession);
        Assert.Null(buffer.CaptureGpu("first frame", ref bitmap));
        Assert.False(buffer.UsesGpu);
    }

    [Theory]
    [InlineData("DXGI", 1920, 1080, true)]
    [InlineData("WGC", 1920, 1080, true)]
    [InlineData("DXGI", 1408, 792, false)]
    [InlineData("GDI", 1920, 1080, false)]
    public void DesktopPatchesRequireNativeGpuFrames(string method, int width, int height, bool expected) =>
        Assert.Equal(expected, DesktopStreamSender.CanPatchDesktop(method, new Size(1920, 1080), (width, height)));

    [Theory]
    [InlineData(0, 65, 49)]
    [InlineData(320, 640, 98)]
    public void GdiStreamDetectsSinglePixelChangesOnReusedFramesAndLayoutChanges(int jpegWidth, int width, int height)
    {
        using var buffer = new CaptureBuffer(jpegWidth);
        string Capture(Color color, string layout = "one")
        {
            var frame = buffer.Get(new Size(width, height));
            frame.SetPixel(width - 1, height - 1, color);
            return buffer.TrackGdiFrame(buffer.PrepareJpeg(frame), layout);
        }
        var first = Capture(Color.Black);
        Assert.Equal(first, Capture(Color.Black));
        var pixel = Color.FromArgb(0, 0, jpegWidth == 0 ? 1 : 4);
        var changed = Capture(pixel);
        Assert.NotEqual(first, changed);
        Assert.Equal(changed, Capture(pixel));
        var remapped = Capture(pixel, "two");
        Assert.NotEqual(changed, remapped);
        Assert.NotEqual(remapped, Capture(Color.Black, "two"));
    }

    [Fact]
    public void RegionRepaintsPreserveTheRestOfTheDesktopAndFramesAlreadyInUse()
    {
        using var canvas = new Bitmap(64, 32, BitmapPool.FrameFormat);
        using var tile = new Bitmap(16, 16);
        using (var g = Graphics.FromImage(canvas)) g.Clear(Color.Black);
        using (var g = Graphics.FromImage(tile)) g.Clear(Color.White);
        using var stream = new MemoryStream();
        stream.Write([0, 16, 0, 0]);
        tile.Save(stream, ImageFormat.Jpeg);
        var payload = stream.ToArray();
        using var decoder = new VideoDecoder(false, true);
        Assert.Throws<InvalidDataException>(() => decoder.Decode(StreamPacketKind.JpegRegion, payload));
        using var baseline = new MemoryStream();
        canvas.Save(baseline, ImageFormat.Jpeg);
        using var initial = decoder.Decode(StreamPacketKind.Jpeg, baseline.ToArray());
        using var first = decoder.Decode(StreamPacketKind.JpegRegion, payload)!;
        using var preview = VideoDecoder.DecodeJpeg(payload[4..]);
        Assert.Equal(16, preview.Width);
        payload[1] = 32;
        using var next = decoder.Decode(StreamPacketKind.JpegRegion, payload)!;
        Assert.Equal(0, initial!.GetPixel(16, 0).R);
        Assert.Equal(0, first.GetPixel(32, 0).R);
        Assert.Equal(255, next.GetPixel(32, 0).R);
        Assert.Equal(255, next.GetPixel(16, 0).R);
        Assert.Equal(0, next.GetPixel(0, 0).R);
        payload[1] = 49;
        Assert.Throws<InvalidDataException>(() => decoder.Decode(StreamPacketKind.JpegRegion, payload));
    }

    [Fact]
    public void JpegRegionsTrackEveryPixelOfTheReusedBitmapAndClipEdgeBlocks()
    {
        using var bitmap = new Bitmap(65, 49);
        var regions = new JpegRegions();
        Assert.Null(regions.Update(bitmap, "one"));
        bitmap.SetPixel(21, 3, Color.FromArgb(255, 0, 0, 1));
        bitmap.SetPixel(34, 17, Color.White);
        Assert.Equal(new Rectangle(16, 0, 32, 32), regions.Update(bitmap, "one"));
        Assert.Equal(Rectangle.Empty, regions.Update(bitmap, "one"));
        bitmap.SetPixel(0, 0, Color.Blue);
        bitmap.SetPixel(64, 48, Color.Red);
        Assert.Null(regions.Update(bitmap, "one"));
        bitmap.SetPixel(64, 48, Color.FromArgb(255, 254, 0, 0));
        Assert.Equal(new Rectangle(64, 48, 1, 1), regions.Update(bitmap, "one"));
        bitmap.SetPixel(1, 1, Color.White);
        Assert.Null(regions.Update(bitmap, "two"));
    }

    [Fact]
    public void MappedDesktopAveragesPaddedRowsWithExactRoundingAndOddTail()
    {
        const int width = 19, height = 3, pitch = width * 8 + 12;
        var source = new byte[height * 2 * pitch];
        new Random(91).NextBytes(source);
        using var half = new Bitmap(width, height);
        var pin = GCHandle.Alloc(source, GCHandleType.Pinned);
        try { CaptureBuffer.CopyHalf(pin.AddrOfPinnedObject(), pitch, half); }
        finally { pin.Free(); }
        for (int y = 0; y < height; y++)
        for (int x = 0; x < width; x++)
        {
            int i = y * 2 * pitch + x * 8;
            int Mean(int p) => (source[p] + source[p + 4] + source[p + pitch] + source[p + pitch + 4] + 2) / 4;
            Assert.Equal(Color.FromArgb(Mean(i + 2), Mean(i + 1), Mean(i)).ToArgb(), half.GetPixel(x, y).ToArgb());
        }
    }

    [Fact]
    public void DirectMobileJpegAveragesEveryPixelAndPreservesDesktopCoordinates()
    {
        using var full = new Bitmap(640, 4);
        full.SetPixel(0, 0, Color.Red); full.SetPixel(1, 0, Color.Lime);
        full.SetPixel(0, 1, Color.Blue); full.SetPixel(1, 1, Color.Black);
        full.SetPixel(639, 3, Color.White);
        using var standard = new CaptureBuffer();
        using var mobile = new CaptureBuffer(320);
        Assert.Same(full, standard.PrepareJpeg(full));
        var image = mobile.PrepareJpeg(full);
        Assert.Equal(new Size(320, 2), image.Size);
        Assert.Equal(Color.FromArgb(64, 64, 64).ToArgb(), image.GetPixel(0, 0).ToArgb());
        Assert.Equal(Color.FromArgb(64, 64, 64).ToArgb(), image.GetPixel(319, 1).ToArgb());
        Assert.Same(image, mobile.PrepareJpeg(full));
        using var source = new CapturedDesktop(image, DateTimeOffset.UtcNow, new(0, 0, 640, 4, "layout"), "", 0, OwnsBitmap: false);
        var frame = DesktopCapture.EncodeJpeg(source, 320, 65, 1, includeBase64: false).Frame;
        Assert.Equal(320, frame.EncodedWidth);
        Assert.Equal(640, frame.Geometry.Width);
    }

    [Fact]
    public void BinaryJpegPreservesBytesWithoutCreatingBase64()
    {
        using var bitmap = new Bitmap(16, 16);
        bitmap.SetPixel(2, 2, Color.CornflowerBlue);
        using var capture = new CapturedDesktop(bitmap, DateTimeOffset.UtcNow,
            new RemoteDebugger.Core.DesktopGeometry(0, 0, 16, 16, "layout"), "fingerprint", 0, OwnsBitmap: false);
        var legacy = DesktopCapture.EncodeJpeg(capture, 1920, 65, 0);
        var binary = DesktopCapture.EncodeJpeg(capture, 1920, 65, 0, includeBase64: false);
        Assert.Empty(binary.Frame.Data);
        Assert.Equal(Convert.FromBase64String(legacy.Frame.Data), binary.Bytes);
    }

    [Fact]
    public void FingerprintChangesOnlyWhenCapturedPixelsChange()
    {
        using var first = new Bitmap(2, 2, PixelFormat.Format32bppArgb);
        using var same = new Bitmap(2, 2, PixelFormat.Format32bppArgb);
        using var changed = new Bitmap(2, 2, PixelFormat.Format32bppArgb);
        first.SetPixel(1, 1, Color.CornflowerBlue);
        same.SetPixel(1, 1, Color.CornflowerBlue);
        changed.SetPixel(1, 1, Color.IndianRed);

        var bounds = new Rectangle(10, 20, 2, 2);
        string firstFingerprint = DesktopCapture.Fingerprint(first, bounds, "layout");

        Assert.Equal(firstFingerprint, DesktopCapture.Fingerprint(same, bounds, "layout"));
        Assert.NotEqual(firstFingerprint, DesktopCapture.Fingerprint(changed, bounds, "layout"));
        Assert.NotEqual(firstFingerprint, DesktopCapture.Fingerprint(first, new Rectangle(11, 20, 2, 2), "layout"));
    }

    [Theory]
    [InlineData("transparent", true)]
    [InlineData("opaque-black", false)]
    [InlineData("colored", false)]
    public void EmptyFrameIgnoresRowPaddingAndRecognizesNonTransparentPixels(string frame, bool expectedEmpty)
    {
        const int width = 2;
        const int height = 2;
        const int rowPitch = width * 4 + 4;
        byte[] bytes = new byte[rowPitch * height];
        if (frame == "opaque-black")
            bytes[3] = byte.MaxValue;
        else if (frame == "colored")
        {
            bytes[0] = 0x7f;
        }
        bytes[rowPitch - 1] = byte.MaxValue;
        bytes[rowPitch * 2 - 1] = byte.MaxValue;

        IntPtr data = Marshal.AllocHGlobal(bytes.Length);
        try
        {
            Marshal.Copy(bytes, 0, data, bytes.Length);
            Assert.Equal(expectedEmpty, DxgiCapture.IsEmptyFrame(data, rowPitch, width, height));
        }
        finally
        {
            Marshal.FreeHGlobal(data);
        }
    }
}
