package com.patrice.remotedebugger;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PointF;
import android.graphics.RectF;
import android.view.GestureDetector;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.ScaleGestureDetector;
import android.view.View;
import android.view.ViewConfiguration;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.function.Consumer;

final class DesktopView extends View {
    private final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final Paint cursorPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path cursorShape = new Path();
    private final Consumer<JSONObject> input;
    private final GestureDetector taps;
    private final ScaleGestureDetector pinch;
    private final int touchSlop;
    private static final long MOVE_INTERVAL_MS = 16;
    private Bitmap frame;
    private SupportClient.Geometry geometry;
    private float zoom = 1, panX, panY, lastFocusX, lastFocusY;
    private float touchX, touchY;
    private boolean multiTouch, moving, doubleTap, longPressed, dragging, controlling = true;
    private boolean keyboardVisible;
    private boolean touchTarget;
    private final LinkedHashMap<Integer, PhoneStroke> phoneStrokes = new LinkedHashMap<>();
    private long phoneGestureStart;
    private String phoneGestureLayout = "";
    private PointF cursor;
    private Point last, typingTarget;
    private long lastMove;

    record Point(int x, int y, String layout) {}
    private static final class PhoneStroke {
        final ArrayList<Point> points = new ArrayList<>();
        final long start;
        long end = -1;
        PhoneStroke(long start) { this.start = start; }
    }

    DesktopView(Context context, Consumer<JSONObject> input) {
        super(context);
        this.input = input;
        setBackgroundColor(0xff000000);
        setContentDescription(context.getString(R.string.live_windows_desktop));
        setFocusable(true);
        touchSlop = ViewConfiguration.get(context).getScaledTouchSlop();
        cursorShape.moveTo(0, 0);
        cursorShape.lineTo(0, 17);
        cursorShape.lineTo(5, 12);
        cursorShape.lineTo(9, 20);
        cursorShape.lineTo(12, 18);
        cursorShape.lineTo(8, 11);
        cursorShape.lineTo(15, 11);
        cursorShape.close();
        taps = new GestureDetector(context, new GestureDetector.SimpleOnGestureListener() {
            @Override public boolean onDown(MotionEvent e) { return true; }
            @Override public boolean onSingleTapConfirmed(MotionEvent e) {
                if (!multiTouch && controlling && !moving) {
                    click(cursorAt(e.getX(), e.getY(), touchTarget || e.isFromSource(InputDevice.SOURCE_MOUSE)), "left", 1);
                    performClick();
                }
                return true;
            }
            @Override public boolean onDoubleTap(MotionEvent e) {
                doubleTap = true;
                return true;
            }
            @Override public void onLongPress(MotionEvent e) {
                if (!multiTouch && controlling && !doubleTap && !moving) {
                    longPressed = true;
                    click(cursorAt(e.getX(), e.getY(), touchTarget || e.isFromSource(InputDevice.SOURCE_MOUSE)), "right", 1);
                }
            }
        });
        pinch = new ScaleGestureDetector(context, new ScaleGestureDetector.SimpleOnScaleGestureListener() {
            @Override public boolean onScale(ScaleGestureDetector d) {
                float next = Math.min(7, Math.max(1, zoom * d.getScaleFactor()));
                float factor = next / zoom;
                float cx = getWidth() / 2f, cy = getHeight() / 2f;
                panX += (cx + panX - d.getFocusX()) * (factor - 1);
                panY += (cy + panY - d.getFocusY()) * (factor - 1);
                zoom = next;
                return true;
            }
        });
        pinch.setQuickScaleEnabled(false);
    }

    void setFrame(Bitmap bitmap, SupportClient.Geometry layout) {
        boolean first = geometry == null;
        if (geometry != null && !geometry.equals(layout)) {
            if (dragging) input.accept(Wire.json("kind", "release"));
            dragging = false;
            last = typingTarget = null;
            cursor = null;
            multiTouch = true;
            fit();
        }
        frame = bitmap;
        geometry = layout;
        // Fill a portrait phone with a readable slice of the landscape desktop. Fit still shows everything.
        if (first && !touchTarget && getWidth() > 0 && getHeight() > getWidth() && bitmap.getWidth() > bitmap.getHeight()) {
            zoom = Math.min(7f, (float) getHeight() * bitmap.getWidth() / (getWidth() * bitmap.getHeight()));
            panX = (rectangle(zoom, 0, 0).width() - getWidth()) / 2f;
        }
        invalidate();
    }

    void clear() {
        frame = null;
        geometry = null;
        dragging = false;
        last = typingTarget = null;
        cursor = null;
        multiTouch = true;
        fit();
    }

    void fit() { zoom = 1; panX = panY = 0; invalidate(); }
    void touchTarget(boolean touch) {
        touchTarget = touch;
        setContentDescription(getContext().getString(touch ? R.string.live_android_screen : R.string.live_windows_desktop));
    }

    void keyboardVisible(boolean visible) {
        keyboardVisible = visible;
        revealTypingTarget();
    }

    @Override protected void onSizeChanged(int width, int height, int oldWidth, int oldHeight) {
        super.onSizeChanged(width, height, oldWidth, oldHeight);
        clampPan();
        revealTypingTarget();
    }

    void revealTypingTarget() {
        if (!keyboardVisible || zoom <= 1 || frame == null || getWidth() == 0 || getHeight() == 0) return;
        Point target = typingTarget != null ? typingTarget : cursorPoint();
        if (target == null) return;

        RectF draw = rectangle(zoom, panX, panY);
        float x = draw.left + (target.x() - geometry.x()) * draw.width() / geometry.width();
        float y = draw.top + (target.y() - geometry.y()) * draw.height() / geometry.height();
        // Keep some room to the right of the insertion point for the text that follows.
        float dx = clamp(x, getWidth() * .15f, getWidth() * .65f) - x;
        float dy = clamp(y, getHeight() * .2f, getHeight() * .75f) - y;
        if (dx == 0 && dy == 0) return;
        panX += dx;
        panY += dy;
        clampPan();
        invalidate();
    }

    void control(boolean enabled) {
        if (!enabled) {
            releaseDrag();
            multiTouch = true;
        }
        controlling = enabled;
        invalidate();
    }

    @Override public boolean performClick() { return super.performClick(); }

    @Override protected void onDraw(Canvas canvas) {
        if (frame == null) return;
        RectF draw = rectangle(zoom, panX, panY);
        canvas.drawBitmap(frame, null, draw, paint);
        if (cursor == null || !controlling || touchTarget) return;
        PointF at = projectCursor(draw);
        canvas.save();
        canvas.translate(at.x, at.y);
        float density = getResources().getDisplayMetrics().density;
        canvas.scale(density, density);
        cursorPaint.setStyle(Paint.Style.FILL);
        cursorPaint.setColor(0xfffafafa);
        canvas.drawPath(cursorShape, cursorPaint);
        cursorPaint.setStyle(Paint.Style.STROKE);
        cursorPaint.setStrokeWidth(1.3f);
        cursorPaint.setColor(0xff151515);
        canvas.drawPath(cursorShape, cursorPaint);
        canvas.restore();
    }

    @Override public boolean onTouchEvent(MotionEvent event) {
        if (touchTarget && event.isFromSource(InputDevice.SOURCE_TOUCHSCREEN)) return phoneTouch(event);
        int action = event.getActionMasked();
        if (action == MotionEvent.ACTION_DOWN) {
            multiTouch = moving = doubleTap = longPressed = false;
            touchX = event.getX();
            touchY = event.getY();
            lastMove = event.getEventTime() - MOVE_INTERVAL_MS;
        }
        if (action == MotionEvent.ACTION_POINTER_DOWN) { multiTouch = true; releaseDrag(); }
        // Move the viewport with the fingers even before the scale detector starts a pinch.
        trackFingerCenter(event, action);
        pinch.onTouchEvent(event);
        if (action == MotionEvent.ACTION_MOVE && (event.getPointerCount() > 1 || pinch.isInProgress())) {
            clampPan();
            invalidate();
        }
        taps.onTouchEvent(event);
        if (!multiTouch && controlling && !longPressed && !pinch.isInProgress()) {
            if (action == MotionEvent.ACTION_MOVE || (action == MotionEvent.ACTION_UP && moving)) moveCursor(event);
            if (action == MotionEvent.ACTION_UP && doubleTap && !moving)
                click(cursorAt(touchX, touchY, touchTarget || event.isFromSource(InputDevice.SOURCE_MOUSE)), "left", 2);
        }
        if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) releaseDrag();
        return true;
    }

    private boolean phoneTouch(MotionEvent event) {
        int action = event.getActionMasked(), changed = event.getActionIndex();
        if (action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_CANCEL) phoneStrokes.clear();
        if (action == MotionEvent.ACTION_CANCEL || !controlling || geometry == null || frame == null) return true;
        long time = event.getEventTime();
        if (action == MotionEvent.ACTION_DOWN) {
            if (point(event.getX(), event.getY()) == null) return true;
            phoneGestureStart = time;
            phoneGestureLayout = geometry.layout();
        }
        if (!geometry.layout().equals(phoneGestureLayout)) { phoneStrokes.clear(); return true; }
        if ((action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_POINTER_DOWN) &&
                (action == MotionEvent.ACTION_DOWN || !phoneStrokes.isEmpty()) && phoneStrokes.size() < PhoneGestures.MAX_STROKES)
            phoneStrokes.put(event.getPointerId(changed), new PhoneStroke(time));

        RectF draw = rectangle(zoom, panX, panY);
        for (int i = 0; i < event.getPointerCount(); i++) {
            var stroke = phoneStrokes.get(event.getPointerId(i));
            if (stroke == null || stroke.end >= 0) continue;
            int x = (int) clamp((event.getX(i) - draw.left) * geometry.width() / draw.width(), 0, geometry.width() - 1);
            int y = (int) clamp((event.getY(i) - draw.top) * geometry.height() / draw.height(), 0, geometry.height() - 1);
            var position = new Point(geometry.x() + x, geometry.y() + y, phoneGestureLayout);
            int last = stroke.points.size() - 1;
            if (last < 0 || !position.equals(stroke.points.get(last))) {
                if (stroke.points.size() < PhoneGestures.MAX_POINTS) stroke.points.add(position);
                else stroke.points.set(last, position);
            }
            if ((action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_POINTER_UP) && i == changed) stroke.end = time;
        }
        if (action == MotionEvent.ACTION_UP && !phoneStrokes.isEmpty()) sendPhoneGesture(time);
        return true;
    }

    private void sendPhoneGesture(long time) {
        var strokes = new JSONArray();
        for (var stroke : phoneStrokes.values()) {
            var points = new JSONArray();
            for (var point : stroke.points) points.put(new JSONArray().put(point.x()).put(point.y()));
            long start = Math.min(1000, stroke.start - phoneGestureStart);
            long duration = Math.max(40, Math.min(1000, (stroke.end < 0 ? time : stroke.end) - stroke.start));
            strokes.put(Wire.json("start", start, "duration", duration, "points", points));
        }
        phoneStrokes.clear();
        input.accept(Wire.json("kind", "touch", "layoutId", phoneGestureLayout, "strokes", strokes));
    }

    @Override protected void onDetachedFromWindow() {
        multiTouch = true;
        releaseDrag();
        super.onDetachedFromWindow();
    }

    private void moveCursor(MotionEvent event) {
        float dx = event.getX() - touchX, dy = event.getY() - touchY;
        if (!moving) {
            boolean mouse = touchTarget || event.isFromSource(InputDevice.SOURCE_MOUSE);
            if (dx * dx + dy * dy <= touchSlop * touchSlop || cursorAt(touchX, touchY, mouse) == null) return;
            moving = true;
            if (doubleTap || mouse) {
                dragging = true;
                input.accept(pointer("down", cursorPoint(), "left", 0));
            }
        }
        RectF draw = rectangle(zoom, panX, panY);
        cursor.x = clamp(cursor.x + dx * geometry.width() / draw.width(), geometry.x(), geometry.x() + geometry.width() - 1);
        cursor.y = clamp(cursor.y + dy * geometry.height() / draw.height(), geometry.y(), geometry.y() + geometry.height() - 1);
        touchX = event.getX();
        touchY = event.getY();
        if (zoom > 1) {
            PointF at = projectCursor(draw);
            float margin = 24 * getResources().getDisplayMetrics().density;
            float xMargin = Math.min(margin, getWidth() / 4f), yMargin = Math.min(margin, getHeight() / 4f);
            panX += clamp(at.x, xMargin, getWidth() - xMargin) - at.x;
            panY += clamp(at.y, yMargin, getHeight() - yMargin) - at.y;
            clampPan();
        }
        invalidate();

        Point at = cursorPoint();
        long time = event.getEventTime();
        boolean finalMove = event.getActionMasked() == MotionEvent.ACTION_UP && !dragging;
        if (!at.equals(last) && (time - lastMove >= MOVE_INTERVAL_MS || finalMove)) {
            input.accept(pointer("move", at, "left", 0));
            last = at;
            lastMove = time;
        }
    }

    private void trackFingerCenter(MotionEvent event, int action) {
        int lifted = action == MotionEvent.ACTION_POINTER_UP ? event.getActionIndex() : -1;
        int active = event.getPointerCount() - (lifted < 0 ? 0 : 1);
        if (active < 2) return;

        float x = 0, y = 0;
        for (int i = 0; i < event.getPointerCount(); i++) {
            if (i == lifted) continue;
            x += event.getX(i);
            y += event.getY(i);
        }
        x /= active;
        y /= active;
        if (action == MotionEvent.ACTION_MOVE && zoom > 1) {
            panX += x - lastFocusX;
            panY += y - lastFocusY;
        }
        lastFocusX = x;
        lastFocusY = y;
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
        Point where = cursorAt(getWidth() / 2f, getHeight() / 2f, false);
        if (where != null) input.accept(pointer("wheel", where, "left", delta));
    }

    private void releaseDrag() {
        if (!dragging) return;
        dragging = false;
        last = cursorPoint();
        input.accept(last == null ? Wire.json("kind", "release") : pointer("up", last, "left", 0));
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
        if ("left".equals(button)) {
            typingTarget = point;
            revealTypingTarget();
        }
        invalidate();
    }

    private static JSONObject pointer(String kind, Point at, String button, int delta) {
        return Wire.json("kind", kind, "x", at.x(), "y", at.y(), "layoutId", at.layout(), "button", button, "delta", delta);
    }

    private Point cursorAt(float x, float y, boolean direct) {
        if (geometry == null || frame == null) return null;
        if (cursor != null && !direct) {
            PointF at = projectCursor(rectangle(zoom, panX, panY));
            if (at.x >= 0 && at.x < getWidth() && at.y >= 0 && at.y < getHeight()) return cursorPoint();
        }
        Point at = point(x, y);
        if (at != null) cursor = new PointF(at.x(), at.y());
        return at;
    }

    private Point cursorPoint() {
        return cursor == null || geometry == null ? null :
                new Point((int) Math.floor(cursor.x), (int) Math.floor(cursor.y), geometry.layout());
    }

    private PointF projectCursor(RectF draw) {
        return new PointF(draw.left + (cursor.x - geometry.x()) * draw.width() / geometry.width(),
                draw.top + (cursor.y - geometry.y()) * draw.height() / geometry.height());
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
        panX = clamp(panX, -h, h);
        panY = clamp(panY, -v, v);
    }

    private static float clamp(float value, float low, float high) { return Math.max(low, Math.min(high, value)); }
}
