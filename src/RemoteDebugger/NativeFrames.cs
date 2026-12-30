#if RD_NATIVE_DESKTOP
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// Bitmaps and mapped GPU rows stay owned and locked by the capture provider.
// These synchronous calls never retain pointers or open the input desktop.
internal static class NativeFrames
{
    private delegate int Rows(nint a, int pitchA, nint b, int pitchB, int width, int height);
    private delegate int Scan(nint a, int pitch, int width, int height);
    private static readonly nint Module = SupportInstaller.UpdateGuard.LoadFramePrep();
    private static T Export<T>(string name) where T : Delegate =>
        Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(Module, name));
    private static readonly Rows Match = Export<Rows>("rd_frame_same");
    private static readonly Rows CopyRows = Export<Rows>("rd_frame_copy");
    private static readonly Rows Scale = Export<Rows>("rd_frame_copy_half");
    private static readonly Scan HasColor = Export<Scan>("rd_frame_visible");
    private static readonly Scan IsZero = Export<Scan>("rd_frame_empty");

    private static bool Checked(int result) => result switch
    {
        0 => false, 1 => true, _ => throw new InvalidDataException("Invalid video surface.")
    };
    internal static bool Visible(BitmapData src) => Checked(HasColor(src.Scan0, src.Stride, src.Width, src.Height));
    internal static bool Empty(nint src, int pitch, int width, int height) => Checked(IsZero(src, pitch, width, height));
    internal static bool Same(BitmapData a, BitmapData b) =>
        a.Width == b.Width && a.Height == b.Height && Checked(Match(a.Scan0, a.Stride, b.Scan0, b.Stride, a.Width, a.Height));
    internal static void Copy(nint src, int pitch, BitmapData target, bool half)
    {
        if ((half ? Scale : CopyRows)(src, pitch, target.Scan0, target.Stride, target.Width, target.Height) != 1)
            throw new InvalidDataException("Invalid video frame size or row pitch.");
    }
}
#endif
