using System.ComponentModel;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// One caller-owned thread and desktop. The bitmap is borrowed until Capture or Dispose.
internal sealed class GdiFrameBuffer : IDisposable
{
    private readonly int thread = Environment.CurrentManagedThreadId;
    private nint screen, memory, dib, original, pixels;
    private Rectangle region;
    private Bitmap? frame;
    private bool disposed;

    internal unsafe Bitmap Capture(Rectangle bounds)
    {
        CheckThread();
        ObjectDisposedException.ThrowIf(disposed, this);
        try
        {
            if (bounds.Width <= 0 || bounds.Height <= 0) throw new ArgumentOutOfRangeException(nameof(bounds));
            int bytes = checked(bounds.Width * 4 * bounds.Height);
            if (frame == null || bounds != region)
            {
                Release();
                region = bounds;
                screen = GetDC(0);
                if (screen == 0) throw new Win32Exception();
                memory = CreateCompatibleDC(screen);
                if (memory == 0) throw new Win32Exception();
                var header = new BitmapInfoHeader { Size = 40, Width = bounds.Width, Height = -bounds.Height, Planes = 1, Bits = 32 };
                dib = CreateDIBSection(screen, in header, 0, out pixels, 0, 0);
                if (dib == 0 || pixels == 0) throw new Win32Exception();
                original = SelectObject(memory, dib);
                if (original is 0 or -1) throw new Win32Exception();
                frame = new Bitmap(bounds.Width, bounds.Height, bounds.Width * 4, PixelFormat.Format32bppRgb, pixels);
            }
            // A clipped copy during a mode change must never expose an earlier frame.
            new Span<byte>((void*)pixels, bytes).Clear();
            const uint copyWithLayeredWindows = 0x00CC0020 | 0x40000000; // SRCCOPY | CAPTUREBLT
            if (!BitBlt(memory, 0, 0, bounds.Width, bounds.Height, screen, bounds.X, bounds.Y, copyWithLayeredWindows))
                throw new Win32Exception();
            if (!GdiFlush()) throw new InvalidOperationException("GDI did not finish copying the screen.");
            return frame;
        }
        catch { Release(); throw; }
    }

    private void CheckThread()
    {
        if (Environment.CurrentManagedThreadId != thread) throw new InvalidOperationException("GDI buffer belongs to another thread.");
    }

    internal void Release()
    {
        CheckThread();
        try { frame?.Dispose(); }
        finally
        {
            frame = null;
            if (original is not (0 or -1)) SelectObject(memory, original);
            if (memory != 0) DeleteDC(memory);
            if (dib != 0) DeleteObject(dib);
            if (screen != 0) ReleaseDC(0, screen);
            screen = memory = dib = original = pixels = 0;
        }
    }

    public void Dispose()
    {
        CheckThread();
        disposed = true;
        Release();
    }

    // Remaining BITMAPINFOHEADER fields are zero, including BI_RGB (uncompressed).
    [StructLayout(LayoutKind.Sequential, Size = 40)]
    private struct BitmapInfoHeader { internal uint Size; internal int Width, Height; internal ushort Planes, Bits; }
    [DllImport("user32.dll", SetLastError = true)] private static extern nint GetDC(nint window);
    [DllImport("user32.dll")] private static extern int ReleaseDC(nint window, nint dc);
    [DllImport("gdi32.dll", SetLastError = true)] private static extern nint CreateCompatibleDC(nint dc);
    [DllImport("gdi32.dll", SetLastError = true)] private static extern nint CreateDIBSection(nint dc, in BitmapInfoHeader header, uint usage, out nint bits, nint section, uint offset);
    [DllImport("gdi32.dll", SetLastError = true)] private static extern nint SelectObject(nint dc, nint value);
    [DllImport("gdi32.dll", SetLastError = true)] private static extern bool BitBlt(nint dst, int x, int y, int width, int height, nint src, int sx, int sy, uint operation);
    [DllImport("gdi32.dll")] private static extern bool GdiFlush();
    [DllImport("gdi32.dll")] private static extern bool DeleteObject(nint value);
    [DllImport("gdi32.dll")] private static extern bool DeleteDC(nint dc);
}
