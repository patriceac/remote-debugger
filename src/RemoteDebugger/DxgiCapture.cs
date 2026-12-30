using System.Drawing.Imaging;
#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
#else
using Vortice.Direct3D;
using Vortice.Direct3D11;
using Vortice.DXGI;
#endif

namespace RemoteDebugger;

// Desktop Duplication reports unchanged desktops without copying or hashing pixels.
// When duplication is unavailable, supported LAN sessions can use the same readback with Windows Graphics Capture.
internal sealed class DxgiCapture : IDisposable
{
    internal long ReadyTicks { get; private set; }
    private readonly string identity = Guid.NewGuid().ToString("N");

#if RD_NATIVE_DESKTOP
    // The pinned Rust module owns the device, duplication or WGC session, and
    // staging texture. Only a locked destination is borrowed by the native copy.
    private delegate int CreateSession(nint name, int length, int width, int height, int allowWgc, out nint session);
    private delegate long ReadSession(GpuHandle session, NativeFrames.GpuStep step, int half, uint waitMs);
    private delegate void CloseSession(nint session);
    private static readonly CreateSession Open = NativeFrames.Export<CreateSession>("rd_dxgi_open");
    private static readonly ReadSession Read = NativeFrames.Export<ReadSession>("rd_dxgi_read");
    private static readonly CloseSession Close = NativeFrames.Export<CloseSession>("rd_dxgi_close");

    private sealed class GpuHandle : SafeHandle
    {
        internal GpuHandle(nint value) : base(0, true) => SetHandle(value);
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { DxgiCapture.Close(handle); return true; }
    }

    private readonly GpuHandle session;
    private readonly Size size;
    internal string Method { get; }

    private DxgiCapture(nint handle, Size size, string method)
    {
        session = new(handle);
        this.size = size;
        Method = method;
    }

    public static unsafe DxgiCapture? Create(string deviceName, Size size, bool allowGraphicsCapture)
    {
        bool wgc = allowGraphicsCapture && OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041);
        fixed (char* name = deviceName)
        {
            int method = Open((nint)name, deviceName.Length, size.Width, size.Height, wgc ? 1 : 0, out var handle);
            return method switch
            {
                0 => null,
                1 or 2 when handle != 0 => new DxgiCapture(handle, size, method == 1 ? "DXGI" : "WGC"),
                _ => throw new InvalidOperationException("GPU capture unavailable.")
            };
        }
    }

    public string Capture(Bitmap target, Bitmap? half, uint waitMs)
    {
        if (target.Size != size || half != null && (2L * half.Width != size.Width || 2L * half.Height != size.Height))
            throw new InvalidOperationException("Desktop duplication geometry changed.");
        var destination = half ?? target;
        BitmapData? pixels = null;
        Exception? fault = null;

        int Step(NativeFrames.GpuOp op, uint wait, out nint data, out int pitch)
        {
            data = 0; pitch = 0;
            try
            {
                switch (op)
                {
                    case NativeFrames.GpuOp.Map:
                        ReadyTicks = WanLatency.Timestamp();
                        return 1;
                    case NativeFrames.GpuOp.Lock when pixels == null:
                        pixels = destination.LockBits(new Rectangle(Point.Empty, destination.Size), ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
                        data = pixels.Scan0; pitch = pixels.Stride;
                        return 1;
                    case NativeFrames.GpuOp.Unlock when pixels != null:
                        var locked = pixels; pixels = null;
                        destination.UnlockBits(locked);
                        return 1;
                    default: return -1;
                }
            }
            catch (Exception ex) { fault ??= ex; return -1; }
        }

        lock (session)
        {
            ObjectDisposedException.ThrowIf(session.IsClosed, this);
            long version;
            try { version = Read(session, Step, half != null ? 1 : 0, waitMs); }
            finally { if (pixels != null) destination.UnlockBits(pixels); }
            if (fault != null) System.Runtime.ExceptionServices.ExceptionDispatchInfo.Throw(fault);
            if (version <= 0) throw new InvalidDataException("Desktop duplication returned no usable surface.");
            return identity + ":" + version;
        }
    }

    public void Dispose() { lock (session) session.Dispose(); }
#else
    private ID3D11Device? device;
    private ID3D11DeviceContext? context;
    private IDXGIOutputDuplication? duplication;
    private ID3D11Texture2D? staging;
    private WindowsGraphicsCapture? graphics;
    internal string Method => graphics == null ? "DXGI" : "WGC";
    private bool hasFrame;
    private long version;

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

#if !RD_NATIVE_DESKTOP
    public void Dispose()
    {
        if (OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041)) graphics?.Dispose();
        graphics = null;
        staging?.Dispose(); staging = null; duplication?.Dispose(); duplication = null;
        context?.Dispose(); context = null; device?.Dispose(); device = null;
    }
#endif
}
