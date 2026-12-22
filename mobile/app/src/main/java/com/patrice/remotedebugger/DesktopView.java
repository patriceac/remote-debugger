package com.patrice.remotedebugger;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RectF;
import android.view.GestureDetector;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.function.Consumer;

final class DesktopView extends View {
    private final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final Consumer<JSONObject> input;
    private final Runnable beginTouch;
    private final GestureDetector singleFinger;
    private final int touchSlop;
    private final float wheelStep;
    private static final long MOVE_INTERVAL_MS = 16;
    private Bitmap frame;
    private ChatGptAction proposal;
    private final Paint marker = new Paint(Paint.ANTI_ALIAS_FLAG);
    private SupportClient.Geometry geometry;
    private enum Gesture { NONE, SINGLE, TWO_FINGERS, SCROLL, PINCH, PAN }
    private Gesture gesture = Gesture.NONE;
    private float zoom = 1, panX, panY, focusX, focusY, span;
    private boolean controlling = true;
    private boolean keyboardVisible;
    private boolean touchTarget;
    private boolean chatOpen;
    private final LinkedHashMap<Integer, PhoneStroke> phoneStrokes = new LinkedHashMap<>();
    private long phoneGestureStart;
    private String phoneGestureLayout = "";
    private Point mouseDrag, scrollTarget, typingTarget;
    private long lastMove;

    record Point(int x, int y, String layout) {}
    record Viewport(SupportClient.Geometry geometry, float zoom, float panX, float panY, Point typingTarget) {}

    Viewport viewport() { return new Viewport(geometry, zoom, panX, panY, typingTarget); }

    // The viewer swaps in a new bitmap for each frame and leaves earlier snapshots intact.
    ChatGptTask.Frame remoteFrame(long received) {
        return frame == null ? null : new ChatGptTask.Frame(frame, geometry, received);
    }

    void proposal(ChatGptAction action) {
        proposal = action != null && action.x() >= 0 ? action : null;
        // Keep the user's scale, but bring an off-screen approval target into view.
        if (proposal != null && frame != null && zoom > 1) {
            RectF draw = rectangle(zoom, panX, panY);
            float scale = draw.width() / (frame.getWidth() * ChatGptTask.imageScale(frame));
            float x = draw.left + proposal.x() * scale, y = draw.top + proposal.y() * scale;
            if (x < 0 || x >= getWidth() || y < 0 || y >= getHeight())
                panBy(getWidth() / 2f - x, getHeight() / 2f - y);
        }
        invalidate();
    }

    void chatOpen(boolean open) {
        if (chatOpen != open) cancelGesture();
        chatOpen = open;
    }

    void restore(Viewport previous) {
        if (previous == null) return;
        geometry = previous.geometry();
        zoom = previous.zoom();
        panX = previous.panX();
        panY = previous.panY();
        typingTarget = previous.typingTarget();
    }

    private static final class PhoneStroke {
        final ArrayList<Point> points = new ArrayList<>();
        final long start;
        long end = -1;
        PhoneStroke(long start) { this.start = start; }
    }

    DesktopView(Context context, Consumer<JSONObject> input, Runnable beginTouch) {
        super(context);
        this.input = input;
        this.beginTouch = beginTouch;
        setBackgroundColor(0xff000000);
        setContentDescription(context.getString(R.string.live_windows_desktop));
        setFocusable(true);
        touchSlop = ViewConfiguration.get(context).getScaledTouchSlop();
        wheelStep = 32 * getResources().getDisplayMetrics().density;
        singleFinger = new GestureDetector(context, new GestureDetector.SimpleOnGestureListener() {
            @Override public boolean onDown(MotionEvent e) { return true; }
            @Override public boolean onSingleTapUp(MotionEvent e) {
                if (gesture == Gesture.SINGLE && controlling) {
                    click(point(e.getX(), e.getY()), "left");
                    performClick();
                }
                return true;
            }
            @Override public void onLongPress(MotionEvent e) {
                if (gesture == Gesture.SINGLE && controlling)
                    click(point(e.getX(), e.getY()), "right");
            }
            @Override public boolean onScroll(MotionEvent start, MotionEvent e, float dx, float dy) {
                if (gesture != Gesture.SINGLE) return false;
                if (touchTarget || e.isFromSource(InputDevice.SOURCE_MOUSE)) {
                    if (controlling) dragMouse(start, e);
                } else panBy(-dx, -dy);
                return true;
            }
        });
        // Send each tap immediately. Windows handles double-click timing at the actual tap positions.
        singleFinger.setOnDoubleTapListener(null);
    }

    void setFrame(Bitmap bitmap, SupportClient.Geometry layout) {
        boolean first = geometry == null;
        if (geometry != null && !geometry.equals(layout)) {
            cancelGesture();
            typingTarget = null;
            fit();
        }
        boolean resuming = frame == null && !first;
        frame = bitmap;
        geometry = layout;
        if (resuming && getWidth() > 0) clampPan();
        if (LatencyTrace.enabled && isHardwareAccelerated()) {
            int id = System.identityHashCode(bitmap);
            getViewTreeObserver().registerFrameCommitCallback(() -> LatencyTrace.mark("commit", id, 0));
        }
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
        cancelGesture();
        typingTarget = null;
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
        if (frame == null) return;
        clampPan();
        revealTypingTarget();
    }

    void revealTypingTarget() {
        if (!keyboardVisible || zoom <= 1 || frame == null || getWidth() == 0 || getHeight() == 0) return;
        Point target = typingTarget;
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
        if (controlling != enabled) cancelGesture();
        controlling = enabled;
    }

    @Override public boolean performClick() { return super.performClick(); }

    @Override protected void onDraw(Canvas canvas) {
        if (frame == null) return;
        RectF draw = rectangle(zoom, panX, panY);
        canvas.drawBitmap(frame, null, draw, paint);
        // Draw the proposed target locally, outside the bitmap shared with the model.
        if (proposal != null) {
            float scale = draw.width() / (frame.getWidth() * ChatGptTask.imageScale(frame));
            float x = draw.left + proposal.x() * scale, y = draw.top + proposal.y() * scale;
            float dp = getResources().getDisplayMetrics().density;
            marker.setStyle(Paint.Style.STROKE);
            for (int pass = 0; pass < 2; pass++) {
                marker.setColor(pass == 0 ? 0xcc101318 : MobileUi.BLUE);
                marker.setStrokeWidth((pass == 0 ? 4 : 2) * dp);
                canvas.drawCircle(x, y, 8 * dp, marker);
                if (proposal.endX() >= 0) canvas.drawLine(x, y, draw.left + proposal.endX() * scale,
                        draw.top + proposal.endY() * scale, marker);
            }
        }
        if (LatencyTrace.enabled) LatencyTrace.mark("draw", System.identityHashCode(frame), 0);
    }

    @Override public boolean onTouchEvent(MotionEvent event) {
        if (LatencyTrace.enabled && (event.getActionMasked() == MotionEvent.ACTION_DOWN || event.getActionMasked() == MotionEvent.ACTION_UP))
            LatencyTrace.mark(event.getActionMasked() == MotionEvent.ACTION_DOWN ? "down" : "up", -1,
                    System.currentTimeMillis() - android.os.SystemClock.uptimeMillis() + event.getEventTime());
        if (touchTarget && event.isFromSource(InputDevice.SOURCE_TOUCHSCREEN)) return phoneTouch(event);
        int action = event.getActionMasked();
        if (action == MotionEvent.ACTION_DOWN) {
            gesture = frame == null ? Gesture.NONE : Gesture.SINGLE;
            if (controlling && frame != null && !touchTarget) beginTouch.run();
        }
        if (action == MotionEvent.ACTION_POINTER_DOWN) {
            cancelGesture();
            if (event.getPointerCount() == 2 && frame != null) twoFingers(event);
        } else if (action == MotionEvent.ACTION_MOVE && event.getPointerCount() == 2 && gesture != Gesture.NONE) {
            twoFingers(event);
        }
        singleFinger.onTouchEvent(event);
        if (action == MotionEvent.ACTION_UP && mouseDrag != null) {
            Point end = point(event.getX(), event.getY());
            input.accept(pointer("up", end != null ? end : mouseDrag, "left", 0));
            mouseDrag = null;
        }
        if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL ||
                action == MotionEvent.ACTION_POINTER_UP) cancelGesture();
        return true;
    }

    private void twoFingers(MotionEvent event) {
        float x = (event.getX(0) + event.getX(1)) / 2, y = (event.getY(0) + event.getY(1)) / 2;
        float distance = (float) Math.hypot(event.getX(1) - event.getX(0), event.getY(1) - event.getY(0));
        if (event.getActionMasked() == MotionEvent.ACTION_POINTER_DOWN) {
            gesture = Gesture.TWO_FINGERS;
            scrollTarget = point(x, y);
        } else {
            // Allow a little drift before a pinch. Lock scrolling only at the first wheel tick.
            if (gesture == Gesture.TWO_FINGERS) {
                float spread = Math.abs(distance - span), travel = Math.abs(y - focusY);
                if (touchTarget || chatOpen || !controlling) {
                    if (spread <= 2 * touchSlop && (zoom <= 1 || Math.hypot(x - focusX, travel) <= touchSlop)) return;
                    gesture = Gesture.PINCH;
                } else if (spread > 2 * touchSlop && spread >= travel) gesture = Gesture.PINCH;
                else if (travel >= wheelStep && travel > spread) gesture = Gesture.SCROLL;
                else return;
            }
            if (gesture == Gesture.SCROLL) {
                int ticks = (int) ((y - focusY) / wheelStep);
                if (controlling && scrollTarget != null && ticks != 0) {
                    input.accept(pointer("wheel", scrollTarget, "left", ticks * 120));
                    focusY += ticks * wheelStep;
                }
                return;
            }
            float next = clamp(zoom * distance / span, 1, 7), factor = next / zoom;
            float cx = getWidth() / 2f, cy = getHeight() / 2f;
            panX = x - cx + (cx + panX - focusX) * factor;
            panY = y - cy + (cy + panY - focusY) * factor;
            zoom = next;
            clampPan();
            invalidate();
        }
        focusX = x;
        focusY = y;
        span = Math.max(1, distance);
    }

    private boolean phoneTouch(MotionEvent event) {
        int action = event.getActionMasked(), changed = event.getActionIndex();
        if (action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_CANCEL) cancelGesture();
        if (geometry == null || frame == null) return true;
        long time = event.getEventTime();
        if (action == MotionEvent.ACTION_DOWN) {
            gesture = Gesture.SINGLE;
            focusX = event.getX();
            focusY = event.getY();
            phoneGestureStart = time;
            phoneGestureLayout = geometry.layout();
        }
        if (gesture == Gesture.NONE || !geometry.layout().equals(phoneGestureLayout)) return true;
        // Android gestures are buffered until finger-up, so a pinch can take over without touching the remote phone.
        if (event.getPointerCount() == 2 && (action == MotionEvent.ACTION_POINTER_DOWN || action == MotionEvent.ACTION_MOVE)) {
            twoFingers(event);
        } else if (zoom > 1 && (gesture == Gesture.SINGLE || gesture == Gesture.PAN)) {
            float dx = event.getX() - focusX, dy = event.getY() - focusY;
            if (gesture == Gesture.PAN || Math.hypot(dx, dy) > touchSlop) {
                gesture = Gesture.PAN;
                panBy(dx, dy);
                focusX = event.getX();
                focusY = event.getY();
            }
        }
        if (gesture == Gesture.PINCH || gesture == Gesture.PAN || gesture == Gesture.TWO_FINGERS && (chatOpen || zoom > 1)) {
            phoneStrokes.clear();
            if (action == MotionEvent.ACTION_POINTER_UP || action == MotionEvent.ACTION_UP) cancelGesture();
            return true;
        }
        if (!controlling || action == MotionEvent.ACTION_DOWN && point(event.getX(), event.getY()) == null) return true;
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
        cancelGesture();
        super.onDetachedFromWindow();
    }

    private void cancelGesture() {
        gesture = Gesture.NONE;
        phoneStrokes.clear();
        if (mouseDrag != null) {
            input.accept(Wire.json("kind", "release"));
            mouseDrag = null;
        }
    }

    private void dragMouse(MotionEvent start, MotionEvent event) {
        if (mouseDrag == null) {
            mouseDrag = point(start.getX(), start.getY());
            if (mouseDrag == null) return;
            input.accept(pointer("down", mouseDrag, "left", 0));
            lastMove = event.getEventTime() - MOVE_INTERVAL_MS;
        }
        Point at = point(event.getX(), event.getY());
        if (at != null && !at.equals(mouseDrag) && event.getEventTime() - lastMove >= MOVE_INTERVAL_MS) {
            input.accept(pointer("move", at, "left", 0));
            mouseDrag = at;
            lastMove = event.getEventTime();
        }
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
        Point where = point(getWidth() / 2f, getHeight() / 2f);
        if (where != null) input.accept(pointer("wheel", where, "left", delta));
    }

    private void click(Point point, String button) {
        if (point == null) return;
        var actions = new JSONArray().put(pointer("down", point, button, 0)).put(pointer("up", point, button, 0));
        input.accept(Wire.json("kind", "batch", "events", actions));
        if ("left".equals(button)) {
            typingTarget = point;
            revealTypingTarget();
        }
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
        panX = clamp(panX, -h, h);
        panY = clamp(panY, -v, v);
    }

    private void panBy(float dx, float dy) {
        panX += dx;
        panY += dy;
        clampPan();
        invalidate();
    }

    private static float clamp(float value, float low, float high) { return Math.max(low, Math.min(high, value)); }
}
