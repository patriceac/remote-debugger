using System.Drawing.Drawing2D;
using System.Windows.Forms;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// PictureBox is non-selectable by default. Remote input is sent only while this
// surface owns focus, so it must explicitly opt in to keyboard selection.
internal sealed class RemoteScreenView : PictureBox
{
    private Point? lastMousePosition;
    private long lastMouseMove;
    private readonly SharedCursor peerCursor = new();
    private DesktopGeometry? cursorGeometry;

    // Round up to a video block so the encoded desktop covers the visible pixels.
    internal static int VideoWidth(Size view, DesktopGeometry? desktop)
    {
        if (view.Width <= 0 || view.Height <= 0) return 1920;
        double width = desktop is { Width: > 0, Height: > 0 }
            ? Math.Min(view.Width, (double)view.Height * desktop.Width / desktop.Height) : view.Width;
        return Math.Clamp((int)Math.Ceiling(width / 32) * 32, 1280, 1920);
    }

    internal void UpdateCursor(CursorPosition? cursor, DesktopGeometry? geometry)
    {
        bool geometryChanged = cursorGeometry != geometry;
        cursorGeometry = geometry;
        peerCursor.Update(cursor, Environment.TickCount64);
        RefreshCursor(geometryChanged);
    }

    internal void RefreshCursor(bool geometryChanged = false)
    {
        if (peerCursor.VisualChanged(Environment.TickCount64) || geometryChanged) Invalidate();
    }

    internal static PointF? MapCursor(DesktopGeometry geometry, Size size, Point point)
    {
        if (geometry.Width <= 0 || geometry.Height <= 0 || size.Width <= 0 || size.Height <= 0 ||
            !new Rectangle(geometry.X, geometry.Y, geometry.Width, geometry.Height).Contains(point)) return null;
        float scale = Math.Min((float)size.Width / geometry.Width, (float)size.Height / geometry.Height);
        return new PointF((size.Width - geometry.Width * scale) / 2 + (point.X - geometry.X) * scale,
            (size.Height - geometry.Height * scale) / 2 + (point.Y - geometry.Y) * scale);
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        base.OnPaint(e);
        if (Image == null || cursorGeometry is not { } geometry || peerCursor.Position is not { } cursor ||
            MapCursor(geometry, ClientSize, new(cursor.X, cursor.Y)) is not { } tip) return;
        float scale = Math.Min((float)Width / geometry.Width, (float)Height / geometry.Height);
        var clip = Rectangle.Round(new RectangleF((Width - geometry.Width * scale) / 2, (Height - geometry.Height * scale) / 2, geometry.Width * scale, geometry.Height * scale));
        peerCursor.Paint(e.Graphics, tip, DeviceDpi / 96f, clip, Environment.TickCount64);
    }

    public RemoteScreenView()
    {
        SetStyle(ControlStyles.Selectable, true);
        TabStop = true;
    }

    protected override bool IsInputKey(Keys keyData) => true;

    internal void ResetMouseMove() => lastMousePosition = null;

    internal bool ShouldForwardMouseMove(Point position, long now)
    {
        // Windows can repeat MouseMove during frame/layout updates while the mouse is still.
        if (lastMousePosition == position || lastMousePosition != null && now - lastMouseMove < 33) return false;
        lastMousePosition = position;
        lastMouseMove = now;
        return true;
    }

    protected override void OnPaintBackground(PaintEventArgs e)
    {
        if (Image is { } frame && frame.PixelFormat == BitmapPool.FrameFormat && SizeMode == PictureBoxSizeMode.Zoom)
        {
            // Only the margins need a background. Keep a pixel around the zoomed image for interpolation.
            if (frame.Size == ClientSize) return;
            float zoom = Math.Min((float)ClientSize.Width / frame.Width, (float)ClientSize.Height / frame.Height);
            int width = (int)(frame.Width * zoom), height = (int)(frame.Height * zoom);
            if (width > 2 && height > 2)
            {
                var state = e.Graphics.Save();
                e.Graphics.ExcludeClip(new Rectangle((ClientSize.Width - width) / 2 + 1, (ClientSize.Height - height) / 2 + 1, width - 2, height - 2));
                try { PaintMargins(e); }
                finally { e.Graphics.Restore(state); }
                return;
            }
        }
        PaintMargins(e);
    }

    private void PaintMargins(PaintEventArgs e)
    {
        base.OnPaintBackground(e);
        if (Image == null) return;
        float scale = DeviceDpi / 96f;
        // Blend the black stripes with a solid background once, then draw them in one pass.
        const int alpha = 40;
        static int Shade(byte channel) => (channel * (255 - alpha) + 127) / 255;
        var color = BackColor is { A: 255 } bg && BackgroundImage == null
            ? Color.FromArgb(Shade(bg.R), Shade(bg.G), Shade(bg.B)) : Color.FromArgb(alpha, Color.Black);
        using var pen = new Pen(color, scale);
        using var stripes = new GraphicsPath();
        int spacing = Math.Max(1, (int)Math.Round(28 * scale));
        for (int x = -Height; x < Width; x += spacing)
        {
            stripes.StartFigure();
            stripes.AddLine(x, Height, x + Height, 0);
        }
        e.Graphics.DrawPath(pen, stripes);
    }
}
