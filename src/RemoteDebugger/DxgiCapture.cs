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
    public string Capture(Bitmap target, Bitmap? half, uint waitMs)
    {
        if (Acquire(target, half, waitMs) is { } frame) return frame;
        Thread.Sleep(20); // An immediate retry can return the same uninitialised surface.
        return Acquire(target, half, waitMs) ?? throw new InvalidOperationException("Desktop duplication returned no usable initial surface.");
    }

#if RD_NATIVE_DESKTOP
    // Rust drives the transaction. Only this synchronous adapter can access the
    // existing session, Vortice objects, and bitmap locks. No COM pointer crosses.
    private string? Acquire(Bitmap target, Bitmap? half, uint waitMs)
    {
        int width = target.Width, height = target.Height;
        if (half != null && (2L * half.Width != width || 2L * half.Height != height))
            throw new InvalidOperationException("Desktop duplication geometry changed.");
        var destination = half ?? target;
        BitmapData? pixels = null;
        IDXGIResource? resource = null;
        bool acquired = false, mapped = false;
        Exception? fault = null;

        int Step(NativeFrames.GpuOp op, uint wait, out nint data, out int pitch)
        {
            data = 0; pitch = 0;
            try
            {
                switch (op)
                {
                    case NativeFrames.GpuOp.Acquire:
                        if (graphics != null && OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041))
                            return graphics.TryCopy(context!, staging!, (int)wait) ? 1 : 0;
                        var result = duplication!.AcquireNextFrame(wait, out var info, out resource);
                        if (result.Code == unchecked((int)0x887A0027)) return 0; // WAIT_TIMEOUT
                        result.CheckError();
                        acquired = true;
                        return info.LastPresentTime == 0 ? 2 : 1;
                    case NativeFrames.GpuOp.Map:
                        ReadyTicks = WanLatency.Timestamp();
                        if (graphics == null)
                        {
                            using var texture = resource!.QueryInterface<ID3D11Texture2D>();
                            var description = texture.Description;
                            if (description.Width != width || description.Height != height || description.Format != Format.B8G8R8A8_UNorm)
                                throw new InvalidOperationException("Desktop duplication geometry changed.");
                            context!.CopyResource(staging!, texture);
                        }
                        context!.Map(staging!, 0, MapMode.Read, Vortice.Direct3D11.MapFlags.None, out var rows).CheckError();
                        mapped = true;
                        // A pitch that exceeds Int32 is rejected by Rust before
                        // reading, while still unwinding Map before ReleaseFrame.
                        data = rows.DataPointer; pitch = unchecked((int)rows.RowPitch);
                        return 1;
                    case NativeFrames.GpuOp.Lock:
                        pixels = destination.LockBits(new Rectangle(Point.Empty, destination.Size), ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
                        data = pixels.Scan0; pitch = pixels.Stride;
                        return 1;
                    case NativeFrames.GpuOp.Unlock when pixels != null:
                        var locked = pixels; pixels = null;
                        destination.UnlockBits(locked);
                        return 1;
                    case NativeFrames.GpuOp.Unmap when mapped:
                        mapped = false;
                        context!.Unmap(staging!, 0);
                        return 1;
                    case NativeFrames.GpuOp.Release when acquired:
                        acquired = false;
                        try { resource?.Dispose(); }
                        finally { resource = null; duplication!.ReleaseFrame().CheckError(); }
                        return 1;
                    default: return -1;
                }
            }
            catch (Exception ex) { fault ??= ex; return -1; }
        }

        int status;
        try { status = NativeFrames.ReadGpu(Step, width, height, graphics != null ? 1 : 0, hasFrame ? 1 : 0, half != null ? 1 : 0, waitMs); }
        finally
        {
            // Backup if interop fails while a resource is still on loan.
            if (pixels != null) Step(NativeFrames.GpuOp.Unlock, 0, out _, out _);
            if (mapped) Step(NativeFrames.GpuOp.Unmap, 0, out _, out _);
            if (acquired) Step(NativeFrames.GpuOp.Release, 0, out _, out _);
            resource?.Dispose();
        }
        if (fault != null) System.Runtime.ExceptionServices.ExceptionDispatchInfo.Throw(fault);
        if (status == 0) return hasFrame ? identity + ":" + version : null;
        if (status != 1) throw new InvalidDataException("Invalid GPU frame.");
        hasFrame = true; version++;
        return identity + ":" + version;
    }
#else
    private string? Acquire(Bitmap target, Bitmap? half, uint waitMs)
    {
        if (graphics != null && OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041))
        {
            if (!graphics.TryCopy(context!, staging!, hasFrame ? (int)waitMs : 450))
                return hasFrame ? identity + ":" + version : null;
            ReadyTicks = WanLatency.Timestamp();
            return ReadPixels(target, half);
        }
        var result = duplication!.AcquireNextFrame(hasFrame ? waitMs : 100u, out var info, out var resource);
        if (result.Code == unchecked((int)0x887A0027)) return hasFrame ? identity + ":" + version : null; // WAIT_TIMEOUT
        result.CheckError();
        try
        {
            using (resource)
            {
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
#endif

    internal static unsafe bool IsEmptyFrame(IntPtr data, int rowPitch, int width, int height)
    {
#if RD_NATIVE_DESKTOP
        return NativeFrames.Empty(data, rowPitch, width, height);
#else
        for (int y = 0; y < height; y++)
            if (new ReadOnlySpan<byte>((byte*)data + y * rowPitch, width * 4).ContainsAnyExcept((byte)0)) return false;
        return true;
#endif
    }

    public void Dispose()
    {
        if (OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041)) graphics?.Dispose();
        graphics = null;
        staging?.Dispose(); staging = null; duplication?.Dispose(); duplication = null;
        context?.Dispose(); context = null; device?.Dispose(); device = null;
    }
}
