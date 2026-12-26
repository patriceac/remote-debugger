using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Runtime.Intrinsics;
using System.Runtime.Intrinsics.X86;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed record ScreenFrame(long Sequence, DateTimeOffset CapturedUtc, DesktopGeometry Geometry, int EncodedWidth, int EncodedHeight, double CaptureEncodeMs, string Mime, string Data, double CopyMs = 0, double JpegMs = 0);
internal sealed record StreamCaptureResult(ScreenFrame? Frame, string Fingerprint);
internal sealed record CapturedDesktop(Bitmap Bitmap, DateTimeOffset CapturedUtc, DesktopGeometry Geometry, string Fingerprint, double CopyMs, bool OwnsBitmap = true, double CaptureMs = 0, string CaptureMethod = "GDI") : IDisposable
{
    public double TotalCaptureMs => CaptureMs > 0 ? CaptureMs : CopyMs;
    public void Dispose() { if (OwnsBitmap) Bitmap.Dispose(); }
}
internal sealed class CaptureBuffer(int jpegWidth = 0, bool allowGraphicsCapture = false, bool allowPrivileged = true, bool deferGpu = false) : IDisposable
{
    private Bitmap? bitmap;
    private Bitmap? preview;
    private DxgiCapture? gpu;
    private Bitmap? previousGdi;
    private string? gdiLayout;
    private string gdiFrame = "";
    private long nextGpuAttempt;
    private int gpuRetries;
    private PrivilegedInputSession? privileged;
    internal int? RequiredConsoleSession { get; } = allowPrivileged ? null : CurrentSession();
    private static int CurrentSession() => ProcessIdentity.ProcessIdToSessionId(Environment.ProcessId, out var session) && session > 0
        ? session : throw new InputBlockedException("No interactive Windows session.");
    public bool UsesGpu => gpu != null;
    internal string Method => gpu?.Method ?? "GDI";
    internal long GpuReadyTicks => gpu?.ReadyTicks ?? 0;
    internal bool WaitForRepaint { get; set; }
    public Bitmap Get(Size size)
    {
        if (bitmap?.Size != size) { bitmap?.Dispose(); bitmap = new Bitmap(size.Width, size.Height, PixelFormat.Format32bppArgb); }
        return bitmap;
    }
    private Bitmap? HalfSize(Size source)
    {
        if (jpegWidth is < 320 or > 3840 || source.Width != 2 * jpegWidth || source.Height % 2 != 0) return null;
        if (preview?.Height != source.Height / 2)
        {
            preview?.Dispose();
            preview = new Bitmap(jpegWidth, source.Height / 2, PixelFormat.Format32bppArgb);
        }
        return preview;
    }
    internal Bitmap PrepareJpeg(Bitmap source)
    {
        if (HalfSize(source.Size) is not { } half) return source;
        var src = source.LockBits(new Rectangle(Point.Empty, source.Size), ImageLockMode.ReadOnly, DesktopCapture.ReadFormat(source));
        try { CopyHalf(src.Scan0, src.Stride, half); }
        finally { source.UnlockBits(src); }
        return half;
    }
    // Keep the captured bitmap for comparison and reuse the older one for the next
    // capture. No dirty rectangle or pixel copy is needed to detect a changed frame.
    internal string TrackGdiFrame(Bitmap image, string layoutId)
    {
        if (previousGdi?.Size != image.Size) { previousGdi?.Dispose(); previousGdi = null; }
        if (previousGdi == null || gdiLayout != layoutId || !SamePixels(image, previousGdi))
            gdiFrame = "gdi:" + Guid.NewGuid().ToString("N");
        gdiLayout = layoutId;
        if (image == preview) preview = previousGdi;
        else bitmap = previousGdi;
        previousGdi = image;
        return gdiFrame;
    }
    private static unsafe bool SamePixels(Bitmap current, Bitmap previous)
    {
        var area = new Rectangle(Point.Empty, current.Size);
        var a = current.LockBits(area, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        try
        {
            var b = previous.LockBits(area, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
            try
            {
                for (int y = 0; y < area.Height; y++)
                {
                    var row = new ReadOnlySpan<uint>((void*)(a.Scan0 + y * a.Stride), area.Width);
                    if (!row.SequenceEqual(new ReadOnlySpan<uint>((void*)(b.Scan0 + y * b.Stride), area.Width))) return false;
                }
                return true;
            }
            finally { previous.UnlockBits(b); }
        }
        finally { current.UnlockBits(a); }
    }
    // Sum adjacent BGRA pixels in 16-bit lanes. Round only once, after summing both rows.
    private static unsafe Vector256<short> PairSums(uint* pixels)
    {
        var order = Vector128.Create((byte)0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15);
        var pairs = Avx2.Shuffle(Avx.LoadVector256((byte*)pixels), Vector256.Create(order, order));
        return Avx2.MultiplyAddAdjacent(pairs, Vector256.Create((sbyte)1));
    }
    internal static unsafe void CopyHalf(IntPtr source, int stride, Bitmap half)
    {
        var dst = half.LockBits(new Rectangle(Point.Empty, half.Size), ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
        try
        {
            for (int y = 0; y < dst.Height; y++)
            {
                var top = (uint*)(source + 2 * y * stride);
                var bottom = (uint*)((byte*)top + stride);
                var row = (uint*)(dst.Scan0 + y * dst.Stride);
                int x = 0;
                if (Avx2.IsSupported)
                {
                    for (; x <= dst.Width - 8; x += 8, top += 16, bottom += 16)
                    {
                        var round = Vector256.Create((short)2);
                        var first = (PairSums(top) + PairSums(bottom) + round) >> 2;
                        var last = (PairSums(top + 8) + PairSums(bottom + 8) + round) >> 2;
                        // Packing acts on each 128-bit lane separately. Restore pixel order.
                        var packed = Avx2.Permute4x64(Avx2.PackUnsignedSaturate(first, last).AsInt64(), 0xd8);
                        Avx.Store(row + x, packed.AsUInt32() | Vector256.Create(0xff000000u));
                    }
                }
                for (; x < dst.Width; x++, top += 2, bottom += 2)
                {
                    const uint rb = 0x00ff00ff, g = 0x0000ff00;
                    uint redBlue = ((top[0] & rb) + (top[1] & rb) + (bottom[0] & rb) + (bottom[1] & rb) + 0x20002) >> 2;
                    uint green = ((top[0] & g) + (top[1] & g) + (bottom[0] & g) + (bottom[1] & g) + 0x200) >> 2;
                    row[x] = 0xff000000 | (redBlue & rb) | (green & g);
                }
            }
        }
        finally { half.UnlockBits(dst); }
    }
    public string? CaptureGpu(string device, ref Bitmap target)
    {
        if (deferGpu) { deferGpu = false; return null; }
        try
        {
            if (gpu == null && Environment.TickCount64 >= nextGpuAttempt)
            {
                nextGpuAttempt = long.MaxValue;
                gpu = DxgiCapture.Create(device, target.Size, allowGraphicsCapture && DesktopCapture.UserDesktopIsActive);
            }
            if (gpu == null) return null;
            var half = HalfSize(target.Size);
            var fingerprint = gpu.Capture(target, half, WaitForRepaint ? 16u : 0u);
            if (half != null) target = half;
            return fingerprint;
        }
        catch (Exception ex) when (ex is not OutOfMemoryException)
        {
            // The outgoing relay stream may still own this output during the first
            // direct capture. Keep delivering GDI frames while it releases duplication.
            gpu?.Dispose(); gpu = null;
            if (gpuRetries < 2)
                nextGpuAttempt = Environment.TickCount64 + 2000 * ++gpuRetries;
            return null;
        }
    }
    public BitmapCaptureResult CapturePrivileged(int monitor, string? fingerprint)
    {
        if (RequiredConsoleSession != null) throw new InputBlockedException("Screen sharing requires the active user desktop.");
        // Keep the agent's authenticated stream in the user process. Only pixels
        // cross the verified service pipe while Windows owns the input desktop.
        gpu?.Dispose(); gpu = null; nextGpuAttempt = gpuRetries = 0;
        privileged ??= new PrivilegedInputSession(async ct => await SupportPlatform.OpenBrokerPipeAsync(ct), () => { });
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(15));
        var data = Task.Run(() => privileged.SendAsync(new { monitor, fingerprint = PairingExchange.ValidHash(fingerprint ?? "") ? fingerprint : null },
            () => true, deadline.Token, operation: "desktop.capture")).GetAwaiter().GetResult();
        var result = data.Deserialize<StreamCaptureResult>(Json.Options) ?? throw new IOException("Missing privileged capture.");
        if (result.Frame is not { } frame) return new(null, result.Fingerprint);
        using var bytes = new MemoryStream(Convert.FromBase64String(frame.Data));
        using var image = Image.FromStream(bytes);
        return new(new CapturedDesktop(new Bitmap(image), frame.CapturedUtc, frame.Geometry, result.Fingerprint, frame.CopyMs,
            CaptureMs: frame.CaptureEncodeMs, CaptureMethod: "GDI/service"), result.Fingerprint);
    }
    public void Dispose() { privileged?.End(); gpu?.Dispose(); bitmap?.Dispose(); preview?.Dispose(); previousGdi?.Dispose(); }
}
internal sealed record BitmapCaptureResult(CapturedDesktop? Capture, string Fingerprint);
internal sealed record EncodedJpeg(ScreenFrame Frame, byte[] Bytes);
public static class DesktopCapture
{
    private static readonly object layoutGate = new();
    private static (string Device, Rectangle Bounds, bool Primary)[] previousLayout = [];
    private static string previousLayoutId = "";
    [DllImport("user32.dll")] private static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll", SetLastError = true)] private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll")] private static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll")] private static extern IntPtr GetThreadDesktop(uint thread);
    [DllImport("kernel32.dll")] private static extern uint GetCurrentThreadId();
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)] private static extern bool GetUserObjectInformation(IntPtr handle, int index, StringBuilder info, int length, out int needed);
    private static string DesktopName(IntPtr desktop) { var name = new StringBuilder(256); return desktop != IntPtr.Zero && GetUserObjectInformation(desktop, 2, name, 512, out _) ? name.ToString() : "<unavailable>"; }
    private static (string Input, string Thread, bool Available) ReadDesktopState()
    {
        IntPtr desktop = OpenInputDesktop(0, false, 1); string inputName = DesktopName(desktop), threadName = DesktopName(GetThreadDesktop(GetCurrentThreadId())); if (desktop != IntPtr.Zero) CloseDesktop(desktop);
        return (inputName, threadName, inputName != "<unavailable>" && inputName == threadName);
    }
    public static object State() { var state = ReadDesktopState(); return new { inputDesktop = state.Input, threadDesktop = state.Thread, available = state.Available }; }
    internal static bool UserDesktopIsActive => ReadDesktopState() is { Available: true, Input: "Default" };
    internal static bool SignInDesktopIsActive => ReadDesktopState().Input.Equals("Winlogon", StringComparison.OrdinalIgnoreCase);
    [DllImport("user32.dll", EntryPoint = "GetUserObjectInformationW", ExactSpelling = true)]
    private static extern bool GetDesktopFlag(IntPtr desktop, int index, out int value, int size, out int needed);

    // Query the bound object directly. Opening a new input desktop can stall during Welcome.
    internal static bool OnInputDesktop(string name)
    {
        var desktop = GetThreadDesktop(GetCurrentThreadId());
        return desktop != IntPtr.Zero && DesktopName(desktop).Equals(name, StringComparison.OrdinalIgnoreCase) &&
            GetDesktopFlag(desktop, 6 /* UOI_IO */, out int active, sizeof(int), out _) && active != 0;
    }
    internal static bool OnSignInDesktop => OnInputDesktop("Winlogon");
    internal static bool IsAvailable => ReadDesktopState().Available;
    internal static bool IsDefaultDesktop => ReadDesktopState().Thread.Equals("Default", StringComparison.OrdinalIgnoreCase);
    public static void RequireDesktop()
    {
        if (!ReadDesktopState().Available) throw new InvalidOperationException("Interactive desktop unavailable or secure desktop active; unlock or handle the Windows prompt locally.");
    }
    public static object Monitors() => Forms.Screen.AllScreens.Select((s, i) => new { index = i, device = s.DeviceName, primary = s.Primary, x = s.Bounds.X, y = s.Bounds.Y, width = s.Bounds.Width, height = s.Bounds.Height }).ToArray();
    public static string LayoutId()
    {
        var screens = Forms.Screen.AllScreens;
        lock (layoutGate)
        {
            if (screens.Length == previousLayout.Length && screens.Select((s, i) => previousLayout[i] == (s.DeviceName, s.Bounds, s.Primary)).All(equal => equal)) return previousLayoutId;
            previousLayout = screens.Select(s => (s.DeviceName, s.Bounds, s.Primary)).ToArray();
            previousLayoutId = Safety.Hash(Json.Text(screens.Select((s, i) => new { index = i, device = s.DeviceName, primary = s.Primary, x = s.Bounds.X, y = s.Bounds.Y, width = s.Bounds.Width, height = s.Bounds.Height })));
            return previousLayoutId;
        }
    }
    public static ScreenFrame Capture(int monitor = 0, int maxWidth = 0, int quality = 75, long sequence = 0)
    {
        var result = CaptureBitmap(monitor, previousFingerprint: null, trackChanges: false);
        using var capture = result.Capture ?? throw new InvalidOperationException("Desktop capture returned no frame.");
        return EncodeJpeg(capture, maxWidth, quality, sequence).Frame;
    }

    internal static StreamCaptureResult CaptureStream(int monitor, int maxWidth, int quality, long sequence, string? previousFingerprint, CaptureBuffer? buffer = null)
    {
        var result = CaptureBitmap(monitor, previousFingerprint, buffer);
        if (result.Capture is not { } capture) return new StreamCaptureResult(null, result.Fingerprint);
        using (capture) return new StreamCaptureResult(EncodeJpeg(capture, maxWidth, quality, sequence).Frame, result.Fingerprint);
    }

    internal static BitmapCaptureResult CaptureBitmap(int monitor, string? previousFingerprint, CaptureBuffer? buffer = null, bool trackChanges = true)
    {
        if (buffer?.RequiredConsoleSession is { } session)
        {
            if (SignedOutDesktop.IsPrivileged || InteractiveProcessLauncher.ActiveConsoleSessionId != session || !UserDesktopIsActive)
                throw new InputBlockedException("Screen sharing requires the active user desktop.");
        }
        else if (SignedOutDesktop.NeedsDispatch) return SignedOutDesktop.Invoke(() => CaptureBitmap(monitor, previousFingerprint, buffer, trackChanges));
        else if (!SignedOutDesktop.IsPrivileged && !IsAvailable)
        {
            using var temporary = buffer == null ? new CaptureBuffer() : null;
            return (buffer ?? temporary!).CapturePrivileged(monitor, previousFingerprint);
        }
        return CaptureBound(monitor, previousFingerprint, buffer, null, trackChanges);
    }

    internal static BitmapCaptureResult CaptureBound(int monitor, string? previousFingerprint, CaptureBuffer? buffer,
        GdiFrameBuffer? surface, bool trackChanges = true)
    {
        IntPtr old = SetThreadDpiAwarenessContext(new IntPtr(-4));
        try
        {
            var sw = Stopwatch.StartNew();
            if (surface == null) RequireDesktop();
            else if (!SignedOutDesktop.IsPrivileged || !OnSignInDesktop || buffer == null)
                throw new InputBlockedException("The Windows sign-in desktop changed.");
            var screens = Forms.Screen.AllScreens;
            if (monitor < -1 || monitor >= screens.Length) throw new ArgumentException("Monitor index unavailable. Refresh monitors.");
            var r = monitor == -1 ? Forms.SystemInformation.VirtualScreen : screens[monitor].Bounds;
            string layoutId = LayoutId(); DateTimeOffset captured = DateTimeOffset.UtcNow;
            double copyStart = sw.Elapsed.TotalMilliseconds;
            var bmp = surface?.Capture(r) ?? buffer?.Get(r.Size) ?? new Bitmap(r.Width, r.Height, PixelFormat.Format32bppArgb);
            string? fingerprint = monitor >= 0 && !SignedOutDesktop.IsPrivileged ? buffer?.CaptureGpu(screens[monitor].DeviceName, ref bmp) : null;
            if (fingerprint == null && surface == null) using (var g = Graphics.FromImage(bmp)) g.CopyFromScreen(r.Location, Point.Empty, r.Size);
            double copyMs = sw.Elapsed.TotalMilliseconds - copyStart;
            if (fingerprint != null) fingerprint = layoutId + "|" + fingerprint;
            else if (buffer != null)
            {
                bmp = buffer.PrepareJpeg(bmp);
                if (!SignedOutDesktop.IsPrivileged) fingerprint = buffer.TrackGdiFrame(bmp, layoutId);
            }
            fingerprint ??= trackChanges ? Fingerprint(bmp, r, layoutId) : "";
            if (previousFingerprint != null && string.Equals(previousFingerprint, fingerprint, StringComparison.Ordinal))
            {
                if (buffer == null) bmp.Dispose();
                return new BitmapCaptureResult(null, fingerprint);
            }
            return new BitmapCaptureResult(new CapturedDesktop(bmp, captured, new DesktopGeometry(r.X, r.Y, r.Width, r.Height, layoutId), fingerprint, copyMs, buffer == null, sw.Elapsed.TotalMilliseconds, buffer?.Method ?? "GDI"), fingerprint);
        }
        catch (Exception ex) when (ex is InvalidOperationException or System.ComponentModel.Win32Exception && !SignedOutDesktop.IsPrivileged && !IsAvailable)
        {
            using var temporary = buffer == null ? new CaptureBuffer() : null;
            return (buffer ?? temporary!).CapturePrivileged(monitor, previousFingerprint);
        }
        finally { SetThreadDpiAwarenessContext(old); }
    }

    internal static EncodedJpeg EncodeJpeg(CapturedDesktop capture, int maxWidth, int quality, long sequence, bool includeBase64 = true)
    {
        var sw = Stopwatch.StartNew();
        int width = maxWidth <= 0 ? capture.Bitmap.Width : Math.Min(capture.Bitmap.Width, Math.Clamp(maxWidth, 320, 3840));
        int height = (int)Math.Round(capture.Bitmap.Height * (double)width / capture.Bitmap.Width);
        using var resized = width != capture.Bitmap.Width ? new Bitmap(width, height, PixelFormat.Format24bppRgb) : null;
        if (resized != null) using (var g = Graphics.FromImage(resized)) { g.InterpolationMode = InterpolationMode.HighQualityBilinear; g.DrawImage(capture.Bitmap, new Rectangle(0, 0, width, height)); }
        using var ms = new MemoryStream(); using var parameters = new EncoderParameters(1); parameters.Param[0] = new EncoderParameter(System.Drawing.Imaging.Encoder.Quality, (long)Math.Clamp(quality, 30, 95));
        double jpegStart = sw.Elapsed.TotalMilliseconds;
        (resized ?? capture.Bitmap).Save(ms, ImageCodecInfo.GetImageEncoders().First(x => x.FormatID == ImageFormat.Jpeg.Guid), parameters);
        double jpegMs = sw.Elapsed.TotalMilliseconds - jpegStart;
        if (ms.Length > 2 * 1024 * 1024) throw new IOException("Encoded image exceeds 2 MiB; lower maxWidth or quality.");
        byte[] bytes = ms.ToArray();
        return new EncodedJpeg(new ScreenFrame(sequence, capture.CapturedUtc, capture.Geometry, width, height, capture.TotalCaptureMs + sw.Elapsed.TotalMilliseconds, "image/jpeg", includeBase64 ? Convert.ToBase64String(bytes) : "", capture.CopyMs, jpegMs), bytes);
    }

    // Keep the native GDI DIB format. Asking GDI+ to add alpha copies the full monitor.
    internal static PixelFormat ReadFormat(Bitmap image) => image.PixelFormat == PixelFormat.Format32bppRgb
        ? PixelFormat.Format32bppRgb : PixelFormat.Format32bppArgb;

    // A black Windows progress screen can have only a few thin white strokes
    // between sample points. Check RGB across the whole surface, ignoring alpha.
    internal static unsafe bool HasVisiblePixels(Bitmap image)
    {
        var area = new Rectangle(Point.Empty, image.Size);
        var data = image.LockBits(area, ImageLockMode.ReadOnly, ReadFormat(image));
        try
        {
            for (int y = 0; y < area.Height; y++)
            {
                var row = (uint*)((byte*)data.Scan0 + y * data.Stride);
                int x = 0;
                if (Avx2.IsSupported)
                {
                    for (; x <= area.Width - 8; x += 8)
                    {
                        var block = Avx.LoadVector256(row + x) & Vector256.Create(0x00ffffffu);
                        if (Vector256.GreaterThanAny(block.AsByte(), Vector256.Create((byte)16))) return true;
                    }
                }
                for (; x < area.Width; x++)
                {
                    uint rgb = row[x] & 0x00ffffff;
                    if ((rgb & 255) > 16 || ((rgb >> 8) & 255) > 16 || (rgb >> 16) > 16) return true;
                }
            }
            return false;
        }
        finally { image.UnlockBits(data); }
    }

    internal static unsafe string Fingerprint(Bitmap bitmap, Rectangle bounds, string layoutId)
    {
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        hash.AppendData(Encoding.UTF8.GetBytes($"{layoutId}|{bounds.X}|{bounds.Y}|{bounds.Width}|{bounds.Height}"));
        var area = new Rectangle(0, 0, bitmap.Width, bitmap.Height);
        var data = bitmap.LockBits(area, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        try
        {
            for (int y = 0; y < bitmap.Height; y++)
            {
                IntPtr address = data.Stride >= 0
                    ? IntPtr.Add(data.Scan0, y * data.Stride)
                    : IntPtr.Add(data.Scan0, (bitmap.Height - 1 - y) * data.Stride);
                hash.AppendData(new ReadOnlySpan<byte>(address.ToPointer(), bitmap.Width * 4));
            }
        }
        finally { bitmap.UnlockBits(data); }
        return Convert.ToHexString(hash.GetHashAndReset());
    }
}
