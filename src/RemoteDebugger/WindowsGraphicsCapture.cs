#if !RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using Vortice.Direct3D11;
using Vortice.DXGI;
using Windows.Graphics.Capture;
using Windows.Graphics.DirectX;
using Windows.Graphics.DirectX.Direct3D11;
using WinRT;

namespace RemoteDebugger;

// Use the system capture indicator. The shared cursor is already rendered by the viewer.
[SupportedOSPlatform("windows10.0.19041")]
internal sealed class WindowsGraphicsCapture : IDisposable
{
    [ComImport, Guid("3628E81B-3CAC-4C60-B7F4-23CE0E0C3356"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IItemFactory
    {
        IntPtr CreateForWindow(IntPtr window, in Guid id);
        IntPtr CreateForMonitor(IntPtr monitor, in Guid id);
    }
    [ComImport, Guid("A9B3D012-3DF2-4EE3-B8D1-8695F457D3C1"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface ISurfaceAccess { IntPtr GetInterface(in Guid id); }
    // IGraphicsCaptureSession2 postdates our minimum SDK. Include IInspectable's three slots.
    [ComImport, Guid("2C39AE40-7D2E-5044-804E-8B6799D4CF9E"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface ICursorSettings
    {
        void GetIids(out uint count, out IntPtr iids);
        IntPtr GetRuntimeClassName();
        int GetTrustLevel();
        byte GetEnabled();
        void SetEnabled(byte enabled);
    }
    [DllImport("d3d11.dll")] private static extern int CreateDirect3D11DeviceFromDXGIDevice(IntPtr dxgi, out IntPtr device);
    private readonly IDirect3DDevice device;
    private readonly Direct3D11CaptureFramePool frames;
    private readonly GraphicsCaptureSession session;
    private readonly GraphicsCaptureItem item;
    private readonly AutoResetEvent ready = new(false);
    private volatile bool closed;

    internal WindowsGraphicsCapture(ID3D11Device d3d, IntPtr monitor, Size size)
    {
        try
        {
            if (!GraphicsCaptureSession.IsSupported()) throw new NotSupportedException();
            using var dxgi = d3d.QueryInterface<IDXGIDevice>();
            Marshal.ThrowExceptionForHR(CreateDirect3D11DeviceFromDXGIDevice(dxgi.NativePointer, out var raw));
            try { device = MarshalInterface<IDirect3DDevice>.FromAbi(raw); } finally { Marshal.Release(raw); }
            raw = GraphicsCaptureItem.As<IItemFactory>().CreateForMonitor(monitor, new Guid("79C3F95B-31F7-4EC2-A464-632EF5D30760"));
            try { item = GraphicsCaptureItem.FromAbi(raw); } finally { Marshal.Release(raw); }
            if (item.Size.Width != size.Width || item.Size.Height != size.Height) throw new InvalidOperationException("Display changed.");
            item.Closed += Closed;
            // A 30 fps viewer can span more than two compositor presents between reads.
            frames = Direct3D11CaptureFramePool.CreateFreeThreaded(device, DirectXPixelFormat.B8G8R8A8UIntNormalized, 3, item.Size);
            frames.FrameArrived += Arrived;
            session = frames.CreateCaptureSession(item);
            session.As<ICursorSettings>().SetEnabled(0);
            session.StartCapture();
        }
        catch { Dispose(); throw; }
    }

    private void Closed(GraphicsCaptureItem sender, object args) => closed = true;
    private void Arrived(Direct3D11CaptureFramePool sender, object args)
    { try { ready.Set(); } catch (ObjectDisposedException) { } }

    internal bool TryCopy(ID3D11DeviceContext context, ID3D11Texture2D target, int waitMs)
    {
        if (closed) throw new InvalidOperationException("Display closed.");
        ready.Reset();
        using var first = frames.TryGetNextFrame() ?? (waitMs > 0 && ready.WaitOne(waitMs) ? frames.TryGetNextFrame() : null);
        if (first == null) return false;
        using var newer = frames.TryGetNextFrame();
        using var latest = newer != null ? frames.TryGetNextFrame() : null;
        var frame = latest ?? newer ?? first;
        using var texture = new ID3D11Texture2D(frame.Surface.As<ISurfaceAccess>().GetInterface(typeof(ID3D11Texture2D).GUID));
        var source = texture.Description;
        var dest = target.Description;
        if (frame.ContentSize.Width != dest.Width || frame.ContentSize.Height != dest.Height ||
            source.Width != dest.Width || source.Height != dest.Height || source.Format != dest.Format)
            throw new InvalidOperationException("Display geometry changed.");
        context.CopyResource(target, texture);
        return true;
    }

    public void Dispose()
    {
        if (item != null) item.Closed -= Closed;
        if (frames != null) frames.FrameArrived -= Arrived;
        session?.Dispose(); frames?.Dispose(); device?.Dispose(); ready.Dispose();
    }
}
#endif
