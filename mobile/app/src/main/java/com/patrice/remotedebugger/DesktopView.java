package com.patrice.remotedebugger;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RectF;
import android.view.GestureDetector;
import android.view.MotionEvent;
import android.view.ScaleGestureDetector;
import android.view.View;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.function.Consumer;

final class DesktopView extends View {
    private final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final Consumer<JSONObject> input;
    private final GestureDetector taps;
    private final ScaleGestureDetector pinch;
    private Bitmap frame;
    private SupportClient.Geometry geometry;
    private float zoom = 1, panX, panY, lastFocusX, lastFocusY;
    private boolean multiTouch, dragging, controlling = true;
    private Point last;
    private long lastMove;

    record Point(int x, int y, String layout) {}

    DesktopView(Context context, Consumer<JSONObject> input) {
        super(context);
        this.input = input;
        setBackgroundColor(0xff000000);
        setContentDescription("Live Windows desktop");
        setFocusable(true);
        taps = new GestureDetector(context, new GestureDetector.SimpleOnGestureListener() {
            @Override public boolean onDown(MotionEvent e) { return true; }
            @Override public boolean onSingleTapConfirmed(MotionEvent e) {
                if (!multiTouch && controlling) { click(point(e.getX(), e.getY()), "left", 1); performClick(); }
                return true;
            }
            @Override public boolean onDoubleTap(MotionEvent e) {
                if (!multiTouch && controlling) click(point(e.getX(), e.getY()), "left", 2);
                return true;
            }
            @Override public void onLongPress(MotionEvent e) {
                if (!multiTouch && controlling && !dragging) click(point(e.getX(), e.getY()), "right", 1);
            }
            @Override public boolean onScroll(MotionEvent down, MotionEvent move, float distanceX, float distanceY) {
                if (multiTouch || !controlling || down == null) return true;
                Point next = point(move.getX(), move.getY());
                if (!dragging) {
                    last = point(down.getX(), down.getY());
                    if (last == null || next == null) return true;
                    input.accept(pointer("down", last, "left", 0));
                    dragging = true;
                }
                long now = android.os.SystemClock.uptimeMillis();
                if (next != null && now - lastMove >= 35) {
                    input.accept(pointer("move", next, "left", 0));
                    last = next;
                    lastMove = now;
                }
                return true;
            }
        });
        pinch = new ScaleGestureDetector(context, new ScaleGestureDetector.SimpleOnScaleGestureListener() {
            @Override public boolean onScaleBegin(ScaleGestureDetector d) {
                lastFocusX = d.getFocusX(); lastFocusY = d.getFocusY();
                return true;
            }
            @Override public boolean onScale(ScaleGestureDetector d) {
                float next = Math.min(7, Math.max(1, zoom * d.getScaleFactor()));
                float factor = next / zoom;
                float cx = getWidth() / 2f, cy = getHeight() / 2f;
                panX = (cx + panX - lastFocusX) * factor + d.getFocusX() - cx;
                panY = (cy + panY - lastFocusY) * factor + d.getFocusY() - cy;
                lastFocusX = d.getFocusX(); lastFocusY = d.getFocusY();
                zoom = next;
                clampPan();
                invalidate();
                return true;
            }
        });
        pinch.setQuickScaleEnabled(false);
    }

    void setFrame(Bitmap bitmap, SupportClient.Geometry layout) {
        if (geometry != null && !geometry.layout().equals(layout.layout())) {
            if (dragging) input.accept(Wire.json("kind", "release"));
            dragging = false;
            last = null;
            fit();
        }
        frame = bitmap;
        geometry = layout;
        invalidate();
    }

    void clear() {
        frame = null;
        geometry = null;
        dragging = false;
        last = null;
        fit();
    }

    void fit() { zoom = 1; panX = panY = 0; invalidate(); }

    void control(boolean enabled) {
        if (!enabled) releaseDrag(null);
        controlling = enabled;
    }

    @Override public boolean performClick() { return super.performClick(); }

    @Override protected void onDraw(Canvas canvas) {
        if (frame != null) canvas.drawBitmap(frame, null, rectangle(zoom, panX, panY), paint);
    }

    @Override public boolean onTouchEvent(MotionEvent event) {
        int action = event.getActionMasked();
        if (action == MotionEvent.ACTION_DOWN) multiTouch = false;
        if (action == MotionEvent.ACTION_POINTER_DOWN) { multiTouch = true; releaseDrag(null); }
        pinch.onTouchEvent(event);
        taps.onTouchEvent(event);
        if (action == MotionEvent.ACTION_UP) releaseDrag(point(event.getX(), event.getY()));
        if (action == MotionEvent.ACTION_CANCEL) releaseDrag(null);
        return true;
    }

    @Override public boolean onGenericMotionEvent(MotionEvent event) {
        if (event.getActionMasked() == MotionEvent.ACTION_SCROLL && controlling) {
            Point p = point(event.getX(), event.getY());
            if (p != null) input.accept(pointer("wheel", p, "left", (int) (120 * event.getAxisValue(MotionEvent.AXIS_VSCROLL))));
            return p != null;
        }
        return super.onGenericMotionEvent(event);
    }

    void scroll(int delta) {
        if (!controlling || geometry == null) return;
        Point where = last != null ? last : point(getWidth() / 2f, getHeight() / 2f);
        if (where != null) input.accept(pointer("wheel", where, "left", delta));
    }

    private void releaseDrag(Point position) {
        if (!dragging) return;
        dragging = false;
        Point at = position == null ? last : position;
        if (at != null) input.accept(pointer("up", at, "left", 0));
    }

    private void click(Point point, String button, int count) {
        if (point == null) return;
        last = point;
        var actions = new JSONArray();
        for (int i = 0; i < count; i++) {
            actions.put(pointer("down", point, button, 0));
            actions.put(pointer("up", point, button, 0));
        }
        input.accept(Wire.json("kind", "batch", "events", actions));
    }

    private static JSONObject pointer(String kind, Point at, String button, int delta) {
        return Wire.json("kind", kind, "x", at.x(), "y", at.y(), "layoutId", at.layout(), "button", button, "delta", delta);
    }

    private Point point(float x, float y) {
        if (geometry == null || frame == null) return null;
        RectF draw = rectangle(zoom, panX, panY);
        if (!draw.contains(x, y)) return null;
        return new Point(geometry.x() + (int) ((x - draw.left) * geometry.width() / draw.width()),
                geometry.y() + (int) ((y - draw.top) * geometry.height() / draw.height()), geometry.layout());
    }

    private RectF rectangle(float scale, float dx, float dy) {
        if (frame == null) return new RectF();
        float fit = Math.min((float) getWidth() / frame.getWidth(), (float) getHeight() / frame.getHeight()) * scale;
        float width = frame.getWidth() * fit, height = frame.getHeight() * fit;
        float left = (getWidth() - width) / 2f + dx, top = (getHeight() - height) / 2f + dy;
        return new RectF(left, top, left + width, top + height);
    }

    private void clampPan() {
        RectF centered = rectangle(zoom, 0, 0);
        float h = Math.max(0, (centered.width() - getWidth()) / 2), v = Math.max(0, (centered.height() - getHeight()) / 2);
        panX = Math.max(-h, Math.min(h, panX));
        panY = Math.max(-v, Math.min(v, panY));
    }
}
