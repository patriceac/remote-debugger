package com.patrice.remotedebugger;

import android.graphics.RectF;
import android.os.Looper;

import org.json.JSONArray;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowAccessibilityService.GestureDispatch;

import java.util.List;

import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
public class PhoneTouchTest {
    private final PhoneCapture.Geometry display = new PhoneCapture.Geometry(1000, 1600, "portrait");
    private PhoneTouch.Input input;
    private List<GestureDispatch> sent;

    @Before public void connect() {
        var service = Robolectric.buildService(PhoneTouch.class).create().get();
        service.onServiceConnected();
        sent = shadowOf(service).getGesturesDispatched();
        input = new PhoneTouch.Input();
    }

    private void send(String kind, int x) {
        assertTrue(input.applyOnPhone(Wire.json("kind", kind, "x", x, "y", 50, "layoutId", display.id()), display, () -> true));
    }

    private void complete(int index) {
        var event = sent.get(index);
        event.callback().onCompleted(event.description());
    }

    @Test public void dragStartsBeforeReleaseAndSendsOnlyTheLatestPendingMove() {
        send("down", 10);
        assertTrue(sent.get(0).description().getStroke(0).willContinue());
        for (int x = 20; x <= 300; x++) send("move", x);
        assertEquals(1, sent.size());
        complete(0);
        assertTrue(sent.get(1).description().getStroke(0).willContinue());
        send("up", 320);
        complete(1);
        var last = sent.get(2).description().getStroke(0);
        assertFalse(last.willContinue());
        var bounds = new RectF();
        last.getPath().computeBounds(bounds, true);
        assertEquals(300, bounds.left, 0);
        assertEquals(320, bounds.right, 0);
    }

    @Test public void disconnectLiftsAtLastSentPointAndDiscardsQueuedMotion() {
        send("down", 10);
        send("move", 300);
        input.close();
        shadowOf(Looper.getMainLooper()).idle();
        complete(0);
        var last = sent.get(1).description().getStroke(0);
        assertFalse(last.willContinue());
        assertEquals(1, last.getDuration());
        complete(1);
        assertEquals(2, sent.size());
    }

    @Test public void cancellationDoesNotRestartTheDragOnTheNextMove() {
        send("down", 10);
        send("move", 300);
        sent.get(0).callback().onCancelled(sent.get(0).description());
        send("move", 320);
        send("up", 330);
        assertEquals(1, sent.size());
    }

    @Test public void quickTapLiftsAfterOneFrameEvenWhenReleasePrecedesTheDownCallback() {
        send("down", 10);
        send("up", 10);
        assertEquals(1, sent.size());
        complete(0);
        var lift = sent.get(1).description().getStroke(0);
        assertFalse(lift.willContinue());
        assertEquals(16, lift.getDuration());
    }

    @Test public void rejectedKeyBetweenDownAndUpStillLiftsTheFinger() {
        var events = new JSONArray()
                .put(Wire.json("kind", "down", "x", 10, "y", 50, "layoutId", display.id()))
                .put(Wire.json("kind", "keyDown", "virtualKey", 0x11))
                .put(Wire.json("kind", "up", "x", 10, "y", 50, "layoutId", display.id()));
        assertFalse(input.applyOnPhone(Wire.json("kind", "batch", "events", events), display, () -> true));
        complete(0);
        assertFalse(sent.get(1).description().getStroke(0).willContinue());
    }

    @Test public void rejectedKeyDoesNotInterruptADrag() {
        send("down", 10);
        var events = new JSONArray().put(Wire.json("kind", "keyDown", "virtualKey", 0x11))
                .put(Wire.json("kind", "move", "x", 30, "y", 50, "layoutId", display.id()));
        assertFalse(input.applyOnPhone(Wire.json("kind", "batch", "events", events), display, () -> true));
        complete(0);
        assertTrue(sent.get(1).description().getStroke(0).willContinue());
    }

    @Test public void aRightClickStillHoldsTheTouch() {
        send("down", 10);
        assertTrue(input.applyOnPhone(Wire.json("kind", "up", "button", "right", "layoutId", display.id(), "x", 10, "y", 50),
                display, () -> true));
        complete(0);
        assertEquals(600, sent.get(1).description().getStroke(0).getDuration());
    }
}
