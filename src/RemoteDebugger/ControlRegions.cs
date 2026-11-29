using System.Drawing.Drawing2D;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

internal static class ControlRegions
{
    public static bool ApplyRounded(Forms.Control control, ref Size appliedSize, int radius)
    {
        Size size = control.ClientSize;
        if (size.Width <= 0 || size.Height <= 0 || (size == appliedSize && control.Region != null)) return false;

        using var path = RoundedPath(new RectangleF(PointF.Empty, size), radius);
        var next = new Region(path);
        var previous = control.Region;
        control.Region = next;
        previous?.Dispose();
        appliedSize = size;
        return true;
    }

    internal static GraphicsPath RoundedPath(RectangleF bounds, float radius)
    {
        float diameter = Math.Min(radius * 2, Math.Min(bounds.Width, bounds.Height));
        var path = new GraphicsPath();
        path.AddArc(bounds.Left, bounds.Top, diameter, diameter, 180, 90);
        path.AddArc(bounds.Right - diameter, bounds.Top, diameter, diameter, 270, 90);
        path.AddArc(bounds.Right - diameter, bounds.Bottom - diameter, diameter, diameter, 0, 90);
        path.AddArc(bounds.Left, bounds.Bottom - diameter, diameter, diameter, 90, 90);
        path.CloseFigure();
        return path;
    }
}
