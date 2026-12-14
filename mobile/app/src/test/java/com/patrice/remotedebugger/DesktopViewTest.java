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
    private long downTime;

    @Before public void setUp() {
        view = new DesktopView(RuntimeEnvironment.getApplication(), remoteInput::add);
        view.layout(0, 0, 400, 300);
        view.setFrame(Bitmap.createBitmap(800, 600, Bitmap.Config.ARGB_8888),
                new SupportClient.Geometry(0, 0, 800, 600, "test"));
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
    }

    @Test public void twoFingerDragPansAfterPinchingAndLiftingBothFingers() {
        pinch();
        RectF zoomed = drawBounds();
        assertTrue("Pinch should enlarge the desktop", zoomed.width() > 400);

        touch(ACTION_DOWN, 130, 150);
        touch(ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT), 130, 150, 270, 150);
        touch(ACTION_MOVE, 90, 120, 230, 120);
        RectF moved = drawBounds();

        assertEquals(zoomed.width(), moved.width(), 0.01f);
        assertEquals(zoomed.left - 40, moved.left, 0.01f);
        assertEquals(zoomed.top - 30, moved.top, 0.01f);
        assertTrue("Two-finger gestures should send no Windows input", remoteInput.isEmpty());
    }

    @Test public void oneFingerSlideMovesTheCursorAndTheViewFollowsAtTheEdge() throws Exception {
        pinch();
        RectF before = drawBounds();
        tap(350, 150);
        advance(ViewConfiguration.getDoubleTapTimeout());
        int start = remoteInput.get(0).getJSONArray("events").getJSONObject(0).getInt("x");
        remoteInput.clear();

        touch(ACTION_DOWN, 180, 150);
        touch(ACTION_MOVE, 300, 150);
        touch(ACTION_UP, 300, 150);
        assertEquals(List.of("move"), kinds());
        int cursorX = remoteInput.get(0).getInt("x");
        assertTrue(cursorX > start);
        assertTrue(drawBounds().left < before.left);

        remoteInput.clear();
        tap(140, 150);
        advance(ViewConfiguration.getDoubleTapTimeout());
        assertEquals(List.of("batch"), kinds());
        assertEquals(cursorX, remoteInput.get(0).getJSONArray("events").getJSONObject(0).getInt("x"));
    }

    @Test public void tapThenDragHoldsLeftButtonFromTheCursorAndReleasesAtTheEnd() throws Exception {
        pinch();
        RectF before = drawBounds();
        tap(350, 150);
        advance(ViewConfiguration.getDoubleTapTimeout());
        int start = remoteInput.get(0).getJSONArray("events").getJSONObject(0).getInt("x");
        remoteInput.clear();

        tap(180, 150);
        touch(ACTION_DOWN, 180, 150);
        assertTrue(remoteInput.isEmpty());
        touch(ACTION_MOVE, 300, 150);
        touch(ACTION_UP, 300, 150);

        assertEquals(List.of("down", "move", "up"), kinds());
        assertEquals("left", remoteInput.get(0).getString("button"));
        assertEquals(start, remoteInput.get(0).getInt("x"));
        assertTrue(remoteInput.get(2).getInt("x") > start);
        assertTrue(drawBounds().left < before.left);
    }

    @Test public void keyboardRevealsTheLastClickAfterPanningAndResizing() throws Exception {
        pinch();
        tap(180, 34);
        advance(ViewConfiguration.getDoubleTapTimeout());
        var target = remoteInput.get(0).getJSONArray("events").getJSONObject(0);
        float targetY = target.getInt("y") / 600f;
        remoteInput.clear();

        touch(ACTION_DOWN, 130, 170);
        touch(ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT), 130, 170, 270, 170);
        touch(ACTION_MOVE, 130, 85, 270, 85);
        touch(ACTION_POINTER_UP | (1 << ACTION_POINTER_INDEX_SHIFT), 130, 85, 270, 85);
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

    @Test public void controllingAPhoneSendsBothFingersAsOneRemoteGesture() throws Exception {
        view.touchTarget(true);
        RectF original = drawBounds();
        pinch();
        assertEquals(original, drawBounds());
        assertEquals(List.of("touch"), kinds());
        var strokes = remoteInput.get(0).getJSONArray("strokes");
        assertEquals(2, strokes.length());
        assertEquals(260, strokes.getJSONObject(0).getJSONArray("points").getJSONArray(0).getInt(0));
        assertEquals(540, strokes.getJSONObject(1).getJSONArray("points").getJSONArray(0).getInt(0));
    }

    @Test public void holdRightClicksAndTwoStationaryTapsDoubleClick() throws Exception {
        touch(ACTION_DOWN, 200, 150);
        advance(ViewConfiguration.getLongPressTimeout());
        touch(ACTION_UP, 200, 150);
        assertEquals(List.of("batch"), kinds());
        var rightClick = remoteInput.get(0).getJSONArray("events");
        assertEquals(2, rightClick.length());
        assertEquals("right", rightClick.getJSONObject(0).getString("button"));
        remoteInput.clear();

        tap(200, 150);
        tap(200, 150);
        advance(ViewConfiguration.getDoubleTapTimeout());
        assertEquals(List.of("batch"), kinds());
        var doubleClick = remoteInput.get(0).getJSONArray("events");
        assertEquals(4, doubleClick.length());
        assertEquals("left", doubleClick.getJSONObject(0).getString("button"));
    }

    private List<String> kinds() { return remoteInput.stream().map(input -> input.optString("kind")).toList(); }

    private void pinch() {
        touch(ACTION_DOWN, 130, 150);
        touch(ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT), 130, 150, 270, 150);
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
