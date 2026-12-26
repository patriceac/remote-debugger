using System.Drawing.Imaging;
using Vortice.Direct3D;
using Vortice.Direct3D11;
using Vortice.DXGI;

namespace RemoteDebugger;

// Desktop Duplication reports unchanged desktops without copying or hashing pixels.
// When duplication is unavailable, supported LAN sessions can use the same readback with Windows Graphics Capture.
internal sealed class DxgiCapture : IDisposable
{
    private ID3D11Device? device;
    private ID3D11DeviceContext? context;
    private IDXGIOutputDuplication? duplication;
    private ID3D11Texture2D? staging;
    private WindowsGraphicsCapture? graphics;
    internal string Method => graphics == null ? "DXGI" : "WGC";
    private bool hasFrame;
    private long version;
    internal long ReadyTicks { get; private set; }
    internal static bool FreshPresentation(long presentedAt, long verified, long now) =>
        verified > 0 && presentedAt > verified && presentedAt <= now;
    private readonly string identity = Guid.NewGuid().ToString("N");

    private DxgiCapture(IDXGIAdapter adapter, IDXGIOutput1 output, Size size, bool allowGraphicsCapture)
    {
        try
        {
            D3D11.D3D11CreateDevice(adapter, DriverType.Unknown, DeviceCreationFlags.BgraSupport,
                [FeatureLevel.Level_11_0], out device, out context).CheckError();
            try { duplication = output.DuplicateOutput(device); }
            catch (SharpGen.Runtime.SharpGenException) when (allowGraphicsCapture)
            {
                if (!OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041)) throw;
                graphics = new WindowsGraphicsCapture(device, output.Description.Monitor, size);
            }
            staging = device.CreateTexture2D(new Texture2DDescription
            {
                Width = (uint)size.Width, Height = (uint)size.Height, Format = Format.B8G8R8A8_UNorm,
                ArraySize = 1, MipLevels = 1, SampleDescription = new SampleDescription(1, 0),
                Usage = ResourceUsage.Staging, CPUAccessFlags = CpuAccessFlags.Read
            });
        }
        catch { Dispose(); throw; }
    }

    public static DxgiCapture? Create(string deviceName, Size size, bool allowGraphicsCapture)
    {
        using var factory = DXGI.CreateDXGIFactory1<IDXGIFactory1>();
        for (uint a = 0; factory.EnumAdapters1(a, out var adapter).Success; a++)
        using (adapter)
            for (uint o = 0; adapter.EnumOutputs(o, out var output).Success; o++)
            using (output)
            {
                var description = output.Description;
                if (description.DeviceName != deviceName) continue;
                if (description.Rotation != ModeRotation.Identity) return null;
                using var output1 = output.QueryInterface<IDXGIOutput1>();
                return new DxgiCapture(adapter, output1, size, allowGraphicsCapture);
            }
        return null;
    }

    // Some drivers return a transparent first surface. Release it and acquire
    // one fresh frame before falling back to GDI.
    public string? Capture(Bitmap target, Bitmap? half, uint waitMs, long freshAfter = 0)
    {
        // Welcome has a 220 ms end-to-end budget. Keep the duplicator on a miss and let GDI try now.
        if (freshAfter > 0) return graphics == null ? Acquire(target, half, waitMs, freshAfter) : null;
        if (Acquire(target, half, waitMs) is { } frame) return frame;
        Thread.Sleep(20); // An immediate retry can return the same uninitialised surface.
        return Acquire(target, half, waitMs) ?? throw new InvalidOperationException("Desktop duplication returned no usable initial surface.");
    }

    private string? Acquire(Bitmap target, Bitmap? half, uint waitMs, long freshAfter = 0)
    {
        if (graphics != null && OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041))
        {
            if (!graphics.TryCopy(context!, staging!, hasFrame ? (int)waitMs : 450))
                return hasFrame ? identity + ":" + version : null;
            ReadyTicks = WanLatency.Timestamp();
            return ReadPixels(target, half);
        }
        var result = duplication!.AcquireNextFrame(hasFrame || freshAfter > 0 ? waitMs : 100u, out var info, out var resource);
        if (result.Code == unchecked((int)0x887A0027)) return hasFrame && freshAfter == 0 ? identity + ":" + version : null; // WAIT_TIMEOUT
        result.CheckError();
        try
        {
            using (resource)
            {
                if (freshAfter > 0 && !FreshPresentation(info.LastPresentTime, freshAfter, System.Diagnostics.Stopwatch.GetTimestamp())) return null;
                if (hasFrame && info.LastPresentTime == 0) return identity + ":" + version;
                ReadyTicks = WanLatency.Timestamp();
                using var texture = resource.QueryInterface<ID3D11Texture2D>();
                var description = texture.Description;
                if (description.Width != target.Width || description.Height != target.Height || description.Format != Format.B8G8R8A8_UNorm)
                    throw new InvalidOperationException("Desktop duplication geometry changed.");
                context!.CopyResource(staging!, texture);
                return ReadPixels(target, half);
            }
        }
        finally { duplication.ReleaseFrame().CheckError(); }
    }

    private unsafe string? ReadPixels(Bitmap target, Bitmap? half)
    {
        context!.Map(staging!, 0, MapMode.Read, Vortice.Direct3D11.MapFlags.None, out var mapped).CheckError();
        try
        {
            if (!hasFrame && IsEmptyFrame(mapped.DataPointer, checked((int)mapped.RowPitch), target.Width, target.Height))
                return null;
            // Mobile JPEG can read the mapped rows directly, skipping the full-size bitmap copy.
            if (half != null) CaptureBuffer.CopyHalf(mapped.DataPointer, checked((int)mapped.RowPitch), half);
            else
            {
                var pixels = target.LockBits(new Rectangle(Point.Empty, target.Size), ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
                try
                {
                    for (int y = 0; y < pixels.Height; y++)
                        Buffer.MemoryCopy((byte*)mapped.DataPointer + y * mapped.RowPitch,
                            (byte*)pixels.Scan0 + y * pixels.Stride, Math.Abs(pixels.Stride), pixels.Width * 4);
                }
                finally { target.UnlockBits(pixels); }
            }
        }
        finally { context.Unmap(staging!, 0); }
        hasFrame = true; version++;
        return identity + ":" + version;
    }

    internal static unsafe bool IsEmptyFrame(IntPtr data, int rowPitch, int width, int height)
    {
        for (int y = 0; y < height; y++)
            if (new ReadOnlySpan<byte>((byte*)data + y * rowPitch, width * 4).ContainsAnyExcept((byte)0)) return false;
        return true;
    }

    public void Dispose()
    {
        if (OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041)) graphics?.Dispose();
        graphics = null;
        staging?.Dispose(); staging = null; duplication?.Dispose(); duplication = null;
        context?.Dispose(); context = null; device?.Dispose(); device = null;
    }
}
