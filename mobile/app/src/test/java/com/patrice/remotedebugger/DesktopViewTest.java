package com.patrice.remotedebugger;

import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.RectF;
import android.os.Looper;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.ViewConfiguration;

import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.time.Duration;
import java.util.ArrayList;
import java.util.List;

import static android.view.MotionEvent.*;
import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
public class DesktopViewTest {
    private final List<JSONObject> remoteInput = new ArrayList<>();
    private DesktopView view;
    private int starts;
    private long downTime;

    @Before public void setUp() {
        view = new DesktopView(RuntimeEnvironment.getApplication(), remoteInput::add, () -> starts++);
        view.layout(0, 0, 400, 300);
        view.setFrame(Bitmap.createBitmap(800, 600, Bitmap.Config.ARGB_8888),
                new SupportClient.Geometry(0, 0, 800, 600, "test"));
    }

    @Test public void touchWarmsTheLinkWithoutSendingAPrematureClick() {
        touch(ACTION_DOWN, 130, 150);
        assertEquals(1, starts);
        assertTrue(remoteInput.isEmpty());
        touch(ACTION_MOVE, 80, 140);
        touch(ACTION_UP, 80, 140);
        assertTrue(remoteInput.isEmpty());
    }

    @Test public void portraitStartsAtTheLeftOfTheDesktopAndFitRestoresTheWholeImage() {
        view.clear();
        view.layout(0, 0, 400, 700);
        view.setFrame(Bitmap.createBitmap(1600, 900, Bitmap.Config.ARGB_8888),
                new SupportClient.Geometry(0, 0, 1600, 900, "wide"));
        assertEquals(700, drawBounds().height(), 0.1f);
        assertEquals(0, drawBounds().left, 0.1f);
        view.fit();
        assertEquals(400, drawBounds().width(), 0.1f);
        reopenViewer();
        assertEquals(400, drawBounds().width(), 0.1f);
    }

    private void reopenViewer() {
        var saved = view.viewport();
        int width = view.getWidth(), height = view.getHeight();
        view = new DesktopView(RuntimeEnvironment.getApplication(), remoteInput::add, () -> starts++);
        view.restore(saved);
        view.layout(0, 0, width, height);
        assertTrue(drawBounds().isEmpty());
        var geometry = saved.geometry();
        view.setFrame(Bitmap.createBitmap(geometry.width(), geometry.height(), Bitmap.Config.ARGB_8888), geometry);
    }

    @Test public void oneFingerPansAfterPinchingAndTapsTargetTheTransformedDesktop() throws Exception {
        pinch();
        RectF zoomed = drawBounds();
        assertTrue("Pinch should enlarge the desktop", zoomed.width() > 400);

        touch(ACTION_DOWN, 130, 150);
        touch(ACTION_MOVE, 90, 120);
        touch(ACTION_UP, 90, 120);
        advance(ViewConfiguration.getDoubleTapTimeout());
        RectF moved = drawBounds();

        assertEquals(zoomed.width(), moved.width(), 0.01f);
        assertEquals(zoomed.left - 40, moved.left, 0.01f);
        assertEquals(zoomed.top - 30, moved.top, 0.01f);
        assertTrue(remoteInput.isEmpty());

        reopenViewer();
        assertEquals(moved, drawBounds());
        tap(350, 75);
        tap(140, 190);
        touch(ACTION_DOWN, 260, 100);
        advance(ViewConfiguration.getLongPressTimeout());
        touch(ACTION_UP, 260, 100);
        advance(ViewConfiguration.getDoubleTapTimeout());
        assertEquals(List.of("batch", "batch", "batch"), kinds());
        assertClick(0, "left", moved, 350, 75);
        assertClick(1, "left", moved, 140, 190);
        assertClick(2, "right", moved, 260, 100);
    }

    @Test public void twoFingerSwipeScrollsTheWindowAtTheStartingMidpointWithoutPanning() throws Exception {
        pinch();
        RectF before = drawBounds();
        assertTrue(remoteInput.isEmpty());

        touch(ACTION_DOWN, 70, 220);
        touch(ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT), 70, 220, 210, 220);
        touch(ACTION_MOVE, 69, 170, 211, 170);
        touch(ACTION_MOVE, 68, 100, 212, 100);
        touch(ACTION_POINTER_UP | (1 << ACTION_POINTER_INDEX_SHIFT), 68, 100, 212, 100);
        touch(ACTION_UP, 68, 100);
        advance(ViewConfiguration.getDoubleTapTimeout());

        assertEquals(before, drawBounds());
        assertFalse(remoteInput.isEmpty());
        for (var event : remoteInput) {
            assertEquals("wheel", event.getString("kind"));
            assertTrue(event.getInt("delta") < 0);
            assertPosition(event, before, 140, 220);
        }
    }

    @Test public void keyboardRevealsTheLastClickAfterPanningAndResizing() throws Exception {
        pinch();
        tap(180, 34);
        advance(ViewConfiguration.getDoubleTapTimeout());
        var target = remoteInput.get(0).getJSONArray("events").getJSONObject(0);
        float targetY = target.getInt("y") / 600f;
        remoteInput.clear();

        touch(ACTION_DOWN, 130, 170);
        touch(ACTION_MOVE, 130, 85);
        touch(ACTION_UP, 130, 85);
        RectF panned = drawBounds();
        assertTrue(panned.top + targetY * panned.height() < 0);

        view.keyboardVisible(true);
        view.layout(0, 0, 400, 140);
        RectF withKeyboard = drawBounds();
        float visibleY = withKeyboard.top + targetY * withKeyboard.height();
        assertTrue(visibleY >= 0 && visibleY < view.getHeight());
        assertTrue(remoteInput.isEmpty());
    }

    @Test public void phoneReceivesOneFingerSwipesAtFitAndAfterZooming() throws Exception {
        view.touchTarget(true);
        for (boolean zoomed : List.of(false, true)) {
            view.chatOpen(zoomed);
            if (zoomed) pinch();
            parallelSwipe();
            assertTrue(remoteInput.isEmpty());
            RectF bounds = drawBounds();
            touch(ACTION_DOWN, 140, 180);
            touch(ACTION_MOVE, 80, 120);
            touch(ACTION_UP, 80, 120);
            assertEquals(bounds, drawBounds());
            assertEquals(List.of("touch"), kinds());
            var strokes = remoteInput.get(0).getJSONArray("strokes");
            assertEquals(1, strokes.length());
            var points = strokes.getJSONObject(0).getJSONArray("points");
            assertPhonePoint(points.getJSONArray(0), bounds, 140, 180);
            assertPhonePoint(points.getJSONArray(points.length() - 1), bounds, 80, 120);
            remoteInput.clear();
        }
    }

    @Test public void pinchAndPanAreLocalOnPhoneButTapsAndHoldsUseTransformedCoordinates() throws Exception {
        view.touchTarget(true);
        pinch();
        RectF zoomed = drawBounds();
        assertTrue(zoomed.width() > 400);
        parallelSwipe();
        RectF moved = drawBounds();
        assertEquals(zoomed.left, moved.left, .01f);
        assertEquals(zoomed.top - 70, moved.top, .01f);
        assertTrue(remoteInput.isEmpty());

        tap(104, 170);
        touch(ACTION_DOWN, 104, 170);
        advance(600);
        touch(ACTION_UP, 104, 170);
        assertEquals(List.of("touch", "touch"), kinds());
        for (int i = 0; i < 2; i++) {
            var stroke = remoteInput.get(i).getJSONArray("strokes").getJSONObject(0);
            assertEquals(i == 1, stroke.getInt("duration") >= 600);
            assertPhonePoint(stroke.getJSONArray("points").getJSONArray(0), moved, 104, 170);
        }
    }

    private static void assertPhonePoint(JSONArray point, RectF bounds, int x, int y) throws Exception {
        assertEquals((int) ((x - bounds.left) * 800 / bounds.width()), point.getInt(0));
        assertEquals((int) ((y - bounds.top) * 600 / bounds.height()), point.getInt(1));
    }

    @Test public void twoFingerChatNavigationIsLocalAndProposalsPreserveZoom() {
        view.chatOpen(true);
        for (boolean phone : List.of(false, true)) {
            view.touchTarget(phone);
            view.fit();
            pinch();
            var zoomed = view.viewport();
            assertTrue(zoomed.zoom() > 1);
            parallelSwipe();
            var moved = view.viewport();
            assertEquals(zoomed.panY() - 70, moved.panY(), .01f);
            view.proposal(new ChatGptAction("tap", null, "", 400, 300, -1, -1, false));
            assertEquals(moved, view.viewport());
            view.proposal(new ChatGptAction("tap", null, "", 0, 0, -1, -1, false));
            assertEquals(moved.zoom(), view.viewport().zoom(), .01f);
            assertEquals(0, drawBounds().left, .01f);
            assertEquals(0, drawBounds().top, .01f);
            view.proposal(null);
            assertTrue(remoteInput.isEmpty());
        }
        view.control(false);
        view.fit();
        pinch();
        parallelSwipe();
        assertTrue(view.viewport().zoom() > 1);
        assertEquals(-70, view.viewport().panY(), .01f);
        assertTrue(remoteInput.isEmpty());
    }

    private void parallelSwipe() {
        touch(ACTION_DOWN, 130, 150);
        touch(ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT), 130, 150, 270, 150);
        touch(ACTION_MOVE, 129, 80, 271, 80); // A small change in finger spacing should not zoom.
        touch(ACTION_POINTER_UP | (1 << ACTION_POINTER_INDEX_SHIFT), 130, 80, 270, 80);
        touch(ACTION_MOVE, 130, 70);
        touch(ACTION_UP, 130, 70);
    }

    @Test public void twoStationaryTapsSendTwoImmediateClicks() throws Exception {
        tap(200, 150);
        assertClick(0, "left", drawBounds(), 200, 150);
        tap(200, 150);
        assertClick(1, "left", drawBounds(), 200, 150);
        advance(ViewConfiguration.getDoubleTapTimeout());
        assertEquals(List.of("batch", "batch"), kinds());
    }

    private void assertClick(int index, String button, RectF bounds, int x, int y) throws Exception {
        var events = remoteInput.get(index).getJSONArray("events");
        assertEquals(2, events.length());
        for (int i = 0; i < 2; i++) {
            var event = events.getJSONObject(i);
            assertEquals(i == 0 ? "down" : "up", event.getString("kind"));
            assertEquals(button, event.getString("button"));
            assertPosition(event, bounds, x, y);
        }
    }

    private static void assertPosition(JSONObject event, RectF bounds, int x, int y) throws Exception {
        assertEquals((int) ((x - bounds.left) * 800 / bounds.width()), event.getInt("x"));
        assertEquals((int) ((y - bounds.top) * 600 / bounds.height()), event.getInt("y"));
    }

    private List<String> kinds() { return remoteInput.stream().map(input -> input.optString("kind")).toList(); }

    private void pinch() {
        touch(ACTION_DOWN, 130, 150);
        touch(ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT), 130, 150, 270, 150);
        touch(ACTION_MOVE, 130, 162, 270, 162); // Slight drift before the fingers spread.
        touch(ACTION_MOVE, 90, 150, 310, 150);
        touch(ACTION_MOVE, 40, 150, 360, 150);
        touch(ACTION_POINTER_UP | (1 << ACTION_POINTER_INDEX_SHIFT), 40, 150, 360, 150);
        touch(ACTION_UP, 40, 150);
    }

    private void tap(float x, float y) {
        touch(ACTION_DOWN, x, y);
        touch(ACTION_UP, x, y);
    }

    private static void advance(long millis) {
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(millis));
    }

    private void touch(int action, float... xy) {
        advance(65);
        long time = SystemClock.uptimeMillis();
        if (action == ACTION_DOWN) downTime = time;
        var properties = new MotionEvent.PointerProperties[xy.length / 2];
        var positions = new MotionEvent.PointerCoords[properties.length];
        for (int i = 0; i < properties.length; i++) {
            properties[i] = new MotionEvent.PointerProperties();
            properties[i].id = i;
            properties[i].toolType = TOOL_TYPE_FINGER;
            positions[i] = new MotionEvent.PointerCoords();
            positions[i].x = xy[i * 2];
            positions[i].y = xy[i * 2 + 1];
        }
        MotionEvent event = MotionEvent.obtain(downTime, time, action, properties.length,
                properties, positions, 0, 0, 1, 1, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
        try { view.onTouchEvent(event); }
        finally { event.recycle(); }
    }

    private RectF drawBounds() {
        var bounds = new RectF();
        view.onDraw(new Canvas() {
            @Override public void drawBitmap(Bitmap frame, Rect source, RectF destination, Paint paint) {
                bounds.set(destination);
            }
        });
        return bounds;
    }
}
