package com.patrice.remotedebugger;

import android.graphics.Bitmap;
import android.os.Looper;
import android.os.SystemClock;

import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.time.Duration;
import java.util.ArrayList;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;

import static com.patrice.remotedebugger.ChatGptResponsesTest.*;
import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34)
public class ChatGptTaskTest implements ChatGptTask.Remote, ChatGptTask.Listener {
    private final ArrayList<JSONObject> requests = new ArrayList<>();
    private SupportClient.Geometry geometry = new SupportClient.Geometry(0, 0, 200, 100, "one");
    private Bitmap screen = Bitmap.createBitmap(100, 50, Bitmap.Config.ARGB_8888);
    private Runnable approve;
    private String answer;
    private int sent, error, lastClick;

    @Override public ChatGptTask.Frame frame() {
        return new ChatGptTask.Frame(screen, geometry, SystemClock.elapsedRealtime());
    }

    @Override public void send(JSONObject input, BooleanSupplier permitted, Consumer<Boolean> result) {
        assertTrue(permitted.getAsBoolean());
        var first = input.optJSONArray("events").optJSONObject(0);
        if ("down".equals(first.optString("kind"))) lastClick = first.optInt("x");
        sent++;
        result.accept(true);
    }

    @Override public void step(String text, ChatGptAction action, Runnable allow) { approve = allow; }
    @Override public void finish(String text, int problem) { answer = text; error = problem; }

    private ChatGptTask start(ChatGptTask.Mode mode, boolean sensitive) {
        return start(mode, Wire.json("kind", "click", "x", 20, "y", 12, "sensitive", sensitive));
    }

    private ChatGptTask start(ChatGptTask.Mode mode, JSONObject... steps) {
        var streams = new String[steps.length + 1];
        for (int i = 0; i < steps.length; i++) {
            streams[i] = completed(Wire.json("type", "function_call", "name", "remote_action", "namespace", "remote",
                    "call_id", "step" + i, "arguments", steps[i].toString()).toString());
        }
        var done = Wire.json("type", "message", "content", new JSONArray().put(Wire.json("type", "output_text", "text", "Done")));
        streams[steps.length] = completed(done.toString());
        var client = fixture(requests, streams);
        var task = new ChatGptTask(Runnable::run, client, this, this, false, mode, new JSONArray());
        task.start("Open settings");
        shadowOf(Looper.getMainLooper()).idle();
        return task;
    }

    @Test public void autoTypesAndNavigatesWithoutAskingUntilTheSensitiveStep() {
        start(ChatGptTask.Mode.AUTO,
                Wire.json("kind", "type", "text", "Bonjour", "sensitive", false),
                Wire.json("kind", "key", "text", "Tab", "sensitive", false),
                Wire.json("kind", "key", "text", "Enter", "sensitive", true));
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(3));
        assertEquals(2, sent);
        assertNotNull(approve);
        approve.run();
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1));
        assertEquals(3, sent);
        assertEquals("Done", answer);
    }

    @Test public void approvalRunsOnceAndOnlyLatestImageIsSentWithTheFollowUp() throws Exception {
        start(ChatGptTask.Mode.ASK, false);
        assertEquals(0, sent);
        var proposal = approve;
        proposal.run();
        proposal.run();
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(400));
        redraw(0xffffffff); // The app is still opening at the usual capture time.
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(300));
        assertEquals(1, requests.size());
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(300));
        assertEquals(1, sent);
        assertEquals(40, lastClick);
        assertEquals("Done", answer);
        var input = requests.get(1).getJSONArray("input");
        assertEquals(1, input.getJSONObject(0).getJSONArray("content").length());
        assertEquals("function_call_output", input.getJSONObject(2).getString("type"));
        assertEquals("input_image", input.getJSONObject(3).getJSONArray("content").getJSONObject(1).getString("type"));
    }

    private void redraw(int color) {
        screen = Bitmap.createBitmap(100, 50, Bitmap.Config.ARGB_8888);
        screen.eraseColor(color);
    }

    @Test public void scrollingDiscardsTheOldClickAndOnlySendsTheReassessedTarget() throws Exception {
        start(ChatGptTask.Mode.AUTO,
                Wire.json("kind", "click", "x", 20, "y", 12, "sensitive", false),
                Wire.json("kind", "click", "x", 60, "y", 12, "sensitive", false));
        redraw(0xffffffff);
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(600));
        redraw(0xff777777);
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(400));
        assertEquals(0, sent);
        assertEquals(1, requests.size());
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(2));
        assertEquals(1, sent);
        assertEquals(120, lastClick);
        assertEquals("Done", answer);
        var skipped = requests.get(1).getJSONArray("input").getJSONObject(2);
        assertEquals("step0", skipped.getString("call_id"));
        assertTrue(skipped.getString("output").startsWith("Not sent"));
    }

    @Test public void approvalCannotCarryOverToAReplacementProposal() {
        var click = Wire.json("kind", "click", "x", 20, "y", 12, "sensitive", true);
        start(ChatGptTask.Mode.AUTO, click, click);
        var stale = approve;
        redraw(0xffffffff);
        stale.run();
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1));
        stale.run();
        assertEquals(0, sent);
        assertNotNull(approve);
        approve.run();
        assertEquals(1, sent);
    }

    @Test public void prolongedMotionAfterInputWaitsLocallyThenResumesWithoutRepeatingIt() {
        start(ChatGptTask.Mode.AUTO, false);
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(500));
        assertEquals(1, sent);
        for (int i = 0; i < 32; i++) {
            redraw(i % 2 == 0 ? 0xffffffff : 0xff000000);
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(350));
        }
        assertNull(answer);
        assertEquals(1, requests.size());
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1));
        assertEquals("Done", answer);
        assertEquals(2, requests.size());
        assertEquals(1, sent);
    }

    @Test public void skippedApprovalsKeepTheTaskAndBudgetWithoutAccumulatingHistory() throws Exception {
        var steps = new JSONObject[14];
        java.util.Arrays.fill(steps, Wire.json("kind", "click", "x", 20, "y", 12, "sensitive", false));
        start(ChatGptTask.Mode.ASK, steps);
        for (int i = 0; i < 13; i++) {
            redraw(i % 2 == 0 ? 0xffffffff : 0xff000000);
            assertNotNull(approve);
            approve.run();
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(31));
            assertEquals(i + 2, requests.size());
            assertEquals(0, sent);
        }
        var next = requests.get(13);
        assertTrue(next.has("tools"));
        var input = next.getJSONArray("input");
        assertTrue(input.toString().contains("Open settings"));
        assertTrue(input.length() <= 4);
        assertNotNull(approve);
        approve.run();
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1));
        assertEquals("Done", answer);
        assertEquals(1, sent);
    }

    @Test public void viewOnlyCannotInvokeTheToolAndStopInvalidatesPendingApproval() {
        start(ChatGptTask.Mode.VIEW, false);
        assertFalse(requests.get(0).has("tools"));
        assertEquals(R.string.chatgpt_invalid, error);
        requests.clear();
        var task = start(ChatGptTask.Mode.AUTO, true);
        assertNotNull(approve);
        task.stop();
        approve.run();
        assertEquals(0, sent);
    }

    @Test public void rotationReplansAutomaticClickUsingTheNewScreenshot() {
        var task = start(ChatGptTask.Mode.AUTO,
                Wire.json("kind", "click", "x", 20, "y", 12, "sensitive", false),
                Wire.json("kind", "click", "x", 30, "y", 70, "sensitive", false));
        geometry = new SupportClient.Geometry(0, 0, 100, 200, "rotation");
        task.displayChanged(geometry);
        screen = Bitmap.createBitmap(50, 100, Bitmap.Config.ARGB_8888);
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(3));
        assertEquals(1, sent);
        assertEquals(60, lastClick);
        assertEquals("Done", answer);
    }
}
