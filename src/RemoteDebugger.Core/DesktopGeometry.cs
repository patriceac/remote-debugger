namespace RemoteDebugger.Core;

public sealed record DesktopGeometry(int X, int Y, int Width, int Height, string LayoutId)
{
#if RD_NATIVE_DESKTOP
    private static class Mapping
    {
        internal delegate int Map(int left, int top, int width, int height, double viewWidth, double viewHeight,
            double x, double y, out int remoteX, out int remoteY);
        internal static readonly Map Apply = NativeSecurity.Export<Map>("rd_viewer_point");
    }

    public (int X, int Y)? MapLetterbox(double viewWidth, double viewHeight, double x, double y) =>
        Mapping.Apply(X, Y, Width, Height, viewWidth, viewHeight, x, y, out int remoteX, out int remoteY) == 1
            ? (remoteX, remoteY) : null;
#else
    public (int X, int Y)? MapLetterbox(double viewWidth, double viewHeight, double x, double y)
    {
        if (Width <= 0 || Height <= 0 || viewWidth <= 0 || viewHeight <= 0) return null;
        double scale = Math.Min(viewWidth / Width, viewHeight / Height);
        double mappedX = (x - (viewWidth - Width * scale) / 2) / scale;
        double mappedY = (y - (viewHeight - Height * scale) / 2) / scale;
        if (mappedX < 0 || mappedY < 0 || mappedX >= Width || mappedY >= Height) return null;
        return (X + (int)mappedX, Y + (int)mappedY);
    }
#endif
}
