#if RD_NATIVE_DESKTOP
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// The host caches thin GDI+ views only. Rust owns and rotates the backing
// planes. Retire all views before freeing a pool or changing its geometry.
internal sealed class NativeCapture : IDisposable
{
    [StructLayout(LayoutKind.Sequential)]
    private unsafe struct Display
    {
        public int X, Y, Width, Height, Primary;
        public fixed char Name[32];
    }
    private unsafe delegate int Select(int index, Display* record, byte* hash);
    private unsafe delegate int HitTest(int x, int y, byte* hash);
    private unsafe delegate int ListDisplays(byte* bytes, nuint capacity);
    private unsafe delegate int State(char* active, char* thread);
    private unsafe delegate int Bound(char* name, int length);
    private static readonly Select Target = NativeFrames.Export<Select>("rd_capture_target");
    private static readonly HitTest PointOnScreen = NativeFrames.Export<HitTest>("rd_capture_point");
    private static readonly ListDisplays List = NativeFrames.Export<ListDisplays>("rd_capture_monitors");
    private static readonly State Query = NativeFrames.Export<State>("rd_capture_desktop");
    private static readonly Bound IsBound = NativeFrames.Export<Bound>("rd_capture_bound");

    internal static unsafe (Rectangle Bounds, string DeviceName, string Id) DisplayAt(int monitor)
    {
        Display record;
        byte* digest = stackalloc byte[32];
        int result = Target(monitor, &record, digest);
        if (result == 0) throw new ArgumentException("Monitor index unavailable. Refresh monitors.");
        if (result != 1) throw new InvalidOperationException("Display layout unavailable.");
        return (new(record.X, record.Y, record.Width, record.Height), new string(record.Name),
            Convert.ToHexString(new ReadOnlySpan<byte>(digest, 32)));
    }

    internal static unsafe (string Id, bool Inside) CheckPoint(int x, int y)
    {
        byte* digest = stackalloc byte[32];
        int result = PointOnScreen(x, y, digest);
        if (result < 0) throw new InvalidOperationException("Display layout unavailable.");
        return (Convert.ToHexString(new ReadOnlySpan<byte>(digest, 32)), result == 1);
    }

    internal static unsafe object Monitors()
    {
        byte[] bytes = new byte[2048];
        for (int attempt = 0; attempt < 2; attempt++)
        {
            int length;
            fixed (byte* p = bytes) length = List(p, (nuint)bytes.Length);
            if (length <= 0) break;
            if (length <= bytes.Length) return System.Text.Json.JsonSerializer.Deserialize<System.Text.Json.JsonElement>(bytes.AsSpan(0, length));
            if (attempt == 0) bytes = new byte[length];
        }
        throw new InvalidOperationException("Display layout unavailable.");
    }

    internal static unsafe (string Input, string Thread, bool Available) DesktopState()
    {
        char* input = stackalloc char[256];
        char* thread = stackalloc char[256];
        int available = Query(input, thread);
        return (input[0] == 0 ? "<unavailable>" : new string(input),
            thread[0] == 0 ? "<unavailable>" : new string(thread), available == 1);
    }

    internal static unsafe bool OnInputDesktop(string name)
    {
        fixed (char* p = name) return IsBound(p, name.Length) == 1;
    }

    [StructLayout(LayoutKind.Sequential)]
    private readonly record struct Bounds(int Width, int Height);
    private delegate nint Create(Bounds full, int jpegWidth);
    private delegate int View(Storage pool, int preview, out Bounds size, out nint pixels);
    private delegate int Compare(Storage pool, int slot, nint layout, int length);
    private unsafe delegate int Delta(Storage pool, nint source, int stride, char* layout, int length, int* bounds);
    private delegate void Free(nint pool);
    private delegate int Scale(Bounds source, int maxWidth, int h264, out Bounds result);
    private static readonly Create Open = NativeFrames.Export<Create>("rd_capture_create");
    private static readonly View Borrow = NativeFrames.Export<View>("rd_capture_view");
    private static readonly Compare Track = NativeFrames.Export<Compare>("rd_capture_track");
    private static readonly Delta Region = NativeFrames.Export<Delta>("rd_capture_region");
    private static readonly Free Close = NativeFrames.Export<Free>("rd_capture_close");
    private static readonly Scale Resize = NativeFrames.Export<Scale>("rd_capture_dimensions");

    private sealed class Storage : SafeHandle
    {
        internal Storage(nint value) : base(0, true) => SetHandle(value);
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { NativeCapture.Close(handle); return true; }
    }

    private readonly Storage storage;
    private readonly Bitmap?[] views = new Bitmap?[3];
    internal Size Size { get; }

    internal NativeCapture(Size size, int jpegWidth = 0)
    {
        Size = size;
        storage = new(Open(new(size.Width, size.Height), jpegWidth));
        if (storage.IsInvalid) throw new InvalidDataException("Invalid capture dimensions.");
    }

    internal Bitmap Full => Get(0)!;
    internal Bitmap? Preview => Get(1);
    private Bitmap? Get(int preview)
    {
        int slot = Borrow(storage, preview, out var size, out var pixels);
        if (slot == -1 && preview == 1) return null;
        if ((uint)slot >= views.Length || pixels == 0) throw new OutOfMemoryException("Cannot allocate the capture surface.");
        // Keep the SafeHandle rooted for as long as a caller holds a borrowed
        // view, even when the last use of the enclosing buffer is inlined.
        return views[slot] ??= new Bitmap(size.Width, size.Height, checked(size.Width * 4),
            PixelFormat.Format32bppArgb, pixels) { Tag = storage };
    }

    internal unsafe bool Changed(Bitmap image, string layout)
    {
        fixed (char* id = layout)
            return Track(storage, Array.IndexOf(views, image), (nint)id, layout.Length) switch
            {
                1 => true, 0 => false, _ => throw new InvalidDataException("Unexpected capture buffer or layout.")
            };
    }

    internal unsafe Rectangle? UpdateRegion(BitmapData src, string layout)
    {
        if (src.Width != Size.Width || src.Height != Size.Height || src.PixelFormat != PixelFormat.Format32bppArgb)
            throw new InvalidDataException("Mismatched JPEG baseline.");
        int* rect = stackalloc int[4];
        fixed (char* id = layout)
            return Region(storage, src.Scan0, src.Stride, id, layout.Length, rect) switch
            {
                0 => null,
                1 => Rectangle.Empty,
                2 => new Rectangle(rect[0], rect[1], rect[2], rect[3]),
                _ => throw new InvalidDataException("Invalid JPEG frame layout.")
            };
    }

    internal static (int Width, int Height) Dimensions(Size source, int maxWidth, bool h264)
    {
        if (Resize(new(source.Width, source.Height), maxWidth, h264 ? 1 : 0, out var size) != 1)
            throw new InvalidDataException("Invalid encoded frame dimensions.");
        return (size.Width, size.Height);
    }

    public void Dispose()
    {
        if (storage.IsClosed) return;
        foreach (var image in views) image?.Dispose();
        storage.Dispose();
    }
}
#endif
