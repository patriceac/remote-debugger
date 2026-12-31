#if RD_NATIVE_DESKTOP
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

internal static class SecurityModule
{
    [System.Runtime.CompilerServices.ModuleInitializer]
    internal static void Register()
    {
        Core.NativeSecurity.Register(() => NativeFrames.Module);
        Core.NativePreferences.Bootstrap = (input, length, emit) =>
            SupportInstaller.UpdateGuard.WithInstallModule<Core.NativePreferences.Query, int>(
                Core.NativePreferences.Export, read => read(input, length, emit));
    }
}

// Rust owns the GPU session. The host lends the locked destination bitmap.
// These synchronous calls never retain pointers or open the input desktop.
internal static class NativeFrames
{
    private delegate int Rows(nint a, int pitchA, nint b, int pitchB, int width, int height);
    [UnmanagedFunctionPointer(CallingConvention.Winapi, SetLastError = true)]
    private delegate int Gdi(nint dst, int x, int y, int width, int height);
    internal enum GpuOp { Acquire = 1, Map, Lock, Unlock, Unmap, Release }
    [UnmanagedFunctionPointer(CallingConvention.Winapi)]
    internal delegate int GpuStep(GpuOp op, uint waitMs, out nint data, out int pitch);
    private delegate int Scan(nint a, int pitch, int width, int height);
    private delegate int Jpeg(nint src, int pitch, int width, int height, int alpha, int targetWidth, int targetHeight, int quality, out nint packet, out double jpegMs);
    private delegate void Free(nint packet, int length);
    internal static readonly nint Module = SupportInstaller.UpdateGuard.LoadFramePrep();
    internal static nint MaintenanceStep => NativeLibrary.GetExport(Module, "rd_maintenance_page_step");
    internal static T Export<T>(string name) where T : Delegate =>
        Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(Module, name));
    private static readonly Rows CopyRows = Export<Rows>("rd_frame_copy");
    private static readonly Gdi CopyDc = Export<Gdi>("rd_capture_gdi");
    private static readonly Rows Scale = Export<Rows>("rd_frame_copy_half");
    private static readonly Scan HasColor = Export<Scan>("rd_frame_visible");
    private static readonly Scan IsZero = Export<Scan>("rd_frame_empty");
    private static readonly Jpeg Encode = Export<Jpeg>("rd_frame_jpeg_encode");
    private static readonly Free FreeJpeg = Export<Free>("rd_frame_jpeg_free");

    internal static void CopyGdi(Graphics destination, Rectangle bounds)
    {
        nint target = destination.GetHdc();
        try
        {
            int result = CopyDc(target, bounds.X, bounds.Y, bounds.Width, bounds.Height);
            if (result == 0) throw new System.ComponentModel.Win32Exception();
            if (result != 1) throw new InvalidDataException("Invalid GDI frame surface.");
        }
        finally { destination.ReleaseHdc(target); }
    }

    internal static byte[] EncodeJpeg(Bitmap image, int width, int height, int quality, out double jpegMs)
    {
        var format = DesktopCapture.ReadFormat(image);
        var data = image.LockBits(new Rectangle(Point.Empty, image.Size), ImageLockMode.ReadOnly, format);
        try
        {
            int length = Encode(data.Scan0, data.Stride, data.Width, data.Height, format == PixelFormat.Format32bppRgb ? 0 : 1,
                width, height, quality, out var packet, out jpegMs);
            if (length == -2) throw new IOException("Encoded image exceeds 2 MiB; lower maxWidth or quality.");
            if (length is <= 0 or > 2097152 || packet == 0) throw new InvalidDataException("Failed to encode the JPEG frame.");
            try
            {
                byte[] bytes = GC.AllocateUninitializedArray<byte>(length);
                Marshal.Copy(packet, bytes, 0, length);
                return bytes;
            }
            finally { FreeJpeg(packet, length); }
        }
        finally { image.UnlockBits(data); }
    }

    private static bool Checked(int result) => result switch
    {
        0 => false, 1 => true, _ => throw new InvalidDataException("Invalid video surface.")
    };
    internal static bool Visible(BitmapData src) => Checked(HasColor(src.Scan0, src.Stride, src.Width, src.Height));
    internal static bool Empty(nint src, int pitch, int width, int height) => Checked(IsZero(src, pitch, width, height));
    internal static void Copy(nint src, int pitch, BitmapData target, bool half)
    {
        if ((half ? Scale : CopyRows)(src, pitch, target.Scan0, target.Stride, target.Width, target.Height) != 1)
            throw new InvalidDataException("Invalid video frame size or row pitch.");
    }
}
#endif
