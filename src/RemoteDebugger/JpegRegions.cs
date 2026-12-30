using System.Buffers.Binary;
using System.Drawing;
using System.Drawing.Imaging;

namespace RemoteDebugger;

// Per-stream baseline at encoded resolution. Capture reuses its bitmap between frames.
internal sealed class JpegRegions : IDisposable
{
#if RD_NATIVE_DESKTOP
    private NativeCapture? baseline;
    public void Dispose() { baseline?.Dispose(); baseline = null; }
#else
    private uint[] previous = [];
    private Size size;
    private string? layout;
    public void Dispose() { previous = []; size = default; layout = null; }

    // Keep the reconstruction private. The UI can still be painting an older frame.
    internal static Bitmap Apply(Bitmap canvas, byte[] payload)
    {
        if (payload.Length <= 4) throw new InvalidDataException("Missing desktop region.");
        int x = BinaryPrimitives.ReadUInt16BigEndian(payload);
        int y = BinaryPrimitives.ReadUInt16BigEndian(payload.AsSpan(2));
        using var stream = new MemoryStream(payload, 4, payload.Length - 4, writable: false);
        using var patch = Image.FromStream(stream);
        if (patch.RawFormat.Guid != ImageFormat.Jpeg.Guid || patch.Width > canvas.Width - x || patch.Height > canvas.Height - y)
            throw new InvalidDataException("Invalid desktop region.");
        using (var graphics = Graphics.FromImage(canvas)) graphics.DrawImageUnscaled(patch, x, y);
        return (Bitmap)canvas.Clone();
    }
#endif

    // Null sends a fresh full image. Empty means the desktop reported a repaint with identical pixels.
    public unsafe Rectangle? Update(Bitmap bitmap, string layoutId)
    {
        var current = bitmap.Size;
#if RD_NATIVE_DESKTOP
        if (bitmap.PixelFormat != PixelFormat.Format32bppArgb) { Dispose(); return null; }
        if (baseline?.Size != current) { Dispose(); baseline = new NativeCapture(current); }
        var pixels = bitmap.LockBits(new Rectangle(Point.Empty, current), ImageLockMode.ReadOnly, bitmap.PixelFormat);
        try { return baseline.UpdateRegion(pixels, layoutId); }
        finally { bitmap.UnlockBits(pixels); }
#else
        bool compare = size == current && layout == layoutId;
        size = default;
        if (bitmap.PixelFormat != PixelFormat.Format32bppArgb) return null;
        int width = current.Width, height = current.Height;
        if (previous.Length != checked(width * height)) previous = new uint[width * height];
        int left = width, right = 0, top = height, bottom = 0;
        var pixels = bitmap.LockBits(new Rectangle(Point.Empty, current), ImageLockMode.ReadOnly, bitmap.PixelFormat);
        try
        {
            for (int y = 0; y < height; y++)
            {
                var row = new ReadOnlySpan<uint>((pixels.Scan0 + y * pixels.Stride).ToPointer(), width);
                var old = previous.AsSpan(y * width, width);
                if (compare)
                {
                    if (row.SequenceEqual(old)) continue;
                    int x = 0;
                    while (x < left && row[x] == old[x]) x++;
                    left = x;
                    x = width;
                    while (x > right && row[x - 1] == old[x - 1]) x--;
                    right = x;
                    top = Math.Min(top, y);
                    bottom = y + 1;
                }
                row.CopyTo(old);
            }
        }
        finally { bitmap.UnlockBits(pixels); }
        size = current;
        layout = layoutId;
        if (bottom == 0) return compare ? Rectangle.Empty : null;
        var region = Rectangle.FromLTRB(left & ~15, top & ~15, Math.Min(width, (right + 15) & ~15), Math.Min(height, (bottom + 15) & ~15));
        return region.Width * region.Height <= previous.Length / 2 ? region : null;
#endif
    }
}
