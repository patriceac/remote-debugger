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
    private final Bitmap screen = Bitmap.createBitmap(100, 50, Bitmap.Config.ARGB_8888);
    private Runnable approve;
    private String answer;
    private int sent, error;

    @Override public ChatGptTask.Frame frame() {
        return new ChatGptTask.Frame(screen, geometry, SystemClock.elapsedRealtime());
    }

    @Override public void send(JSONObject input, BooleanSupplier permitted, Consumer<Boolean> result) {
        assertTrue(permitted.getAsBoolean());
        assertEquals(40, input.optJSONArray("events").optJSONObject(0).optInt("x"));
        sent++;
        result.accept(true);
    }

    @Override public void step(String text, ChatGptAction action, Runnable allow) { approve = allow; }
    @Override public void finish(String text, int problem) { answer = text; error = problem; }

    private ChatGptTask start(ChatGptTask.Mode mode, boolean sensitive) {
        var call = Wire.json("type", "function_call", "name", "remote_action", "namespace", "remote",
                "call_id", "step1", "arguments", Wire.json("kind", "click", "x", 20, "y", 12, "sensitive", sensitive).toString());
        var done = Wire.json("type", "message", "content", new JSONArray().put(Wire.json("type", "output_text", "text", "Done")));
        var client = fixture(requests, completed(call.toString()), completed(done.toString()));
        var task = new ChatGptTask(Runnable::run, client, this, this, false, mode, new JSONArray());
        task.start("Open settings");
        shadowOf(Looper.getMainLooper()).idle();
        return task;
    }

    @Test public void approvalRunsOnceAndOnlyLatestImageIsSentWithTheFollowUp() throws Exception {
        start(ChatGptTask.Mode.ASK, false);
        assertEquals(0, sent);
        var proposal = approve;
        proposal.run();
        proposal.run();
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1));
        assertEquals(1, sent);
        assertEquals("Done", answer);
        var input = requests.get(1).getJSONArray("input");
        assertEquals(1, input.getJSONObject(0).getJSONArray("content").length());
        assertEquals("function_call_output", input.getJSONObject(2).getString("type"));
        assertEquals("input_image", input.getJSONObject(3).getJSONArray("content").getJSONObject(1).getString("type"));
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

    @Test public void aNewLayoutInvalidatesEvenAnAutomaticClick() {
        start(ChatGptTask.Mode.AUTO, false);
        geometry = new SupportClient.Geometry(0, 0, 100, 200, "rotation");
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1));
        assertEquals(R.string.chatgpt_changed, error);
        assertEquals(0, sent);
    }
}
