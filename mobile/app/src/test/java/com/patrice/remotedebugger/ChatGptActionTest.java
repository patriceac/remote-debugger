package com.patrice.remotedebugger;

import org.json.JSONObject;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.io.IOException;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
public class ChatGptActionTest {
    private static final SupportClient.Geometry PC = new SupportClient.Geometry(-1920, 40, 1920, 1080, "left");
    private static final SupportClient.Geometry PHONE = new SupportClient.Geometry(0, 0, 1080, 1920, "portrait");

    private static ChatGptAction parse(boolean phone, String kind, Object... fields) throws Exception {
        String args = Wire.json(fields).put("kind", kind).put("sensitive", true).toString();
        return ChatGptAction.parse(args, phone, true, phone ? PHONE : PC, phone ? 540 : 960, phone ? 960 : 540);
    }

    @Test public void windowsEventsUseMonitorOffsetsAndKeepApprovalInScreenshotPixels() throws Exception {
        var action = parse(false, "double_click", "x", 400, "y", 20, "text", JSONObject.NULL);
        assertTrue(action.sensitive());
        assertEquals(400, action.x());
        var events = action.input().getJSONArray("events");
        assertEquals(4, events.length());
        for (int i = 0; i < 4; i++) {
            var e = events.getJSONObject(i);
            assertEquals(i % 2 == 0 ? "down" : "up", e.getString("kind"));
            assertEquals(-1120, e.getInt("x"));
            assertEquals(80, e.getInt("y"));
            assertEquals("left", e.getString("layoutId"));
        }
        assertEquals(13, parse(false, "key", "text", "Enter").input().getJSONArray("events").getJSONObject(0).getInt("virtualKey"));
    }

    @Test public void swipeIsAcceptedByThePhoneOnlyForTheOriginalDisplay() throws Exception {
        var action = parse(true, "swipe", "x", 260, "y", 730, "end_x", 260, "end_y", 170);
        var input = action.input();
        assertEquals("[520,340]", input.getJSONArray("strokes").getJSONObject(0).getJSONArray("points").getJSONArray(1).toString());
        assertNotNull(PhoneGestures.read(input, new PhoneCapture.Geometry(1080, 1920, "portrait")));
        assertNull(PhoneGestures.read(input, new PhoneCapture.Geometry(1920, 1080, "landscape")));
        assertEquals("café", parse(true, "type", "text", "café").input().getString("text"));
    }

    @Test public void rejectInputsBeyondTheGrantedToolOrScreenshot() throws Exception {
        var wait = Wire.json("kind", "wait", "sensitive", false);
        assertNull(ChatGptAction.parse(wait.toString(), false, false, PC, 960, 540).input());
        assertThrows(IOException.class, () -> ChatGptAction.parse(wait.put("kind", "home").toString(), true, false, PHONE, 540, 960));
        assertThrows(IOException.class, () -> ChatGptAction.parse("{\"kind\":\"home\"}", true, true, PHONE, 540, 960));
        assertThrows(IOException.class, () -> parse(true, "tap", "x", 540, "y", 80));
        assertThrows(IOException.class, () -> parse(true, "swipe", "x", 1, "y", 1, "end_x", 1, "end_y", 500));
        assertThrows(IOException.class, () -> parse(false, "click", "x", "4", "y", 0));
        assertThrows(IOException.class, () -> parse(false, "click", "x", 1, "y", 1, "text", "unexpected"));
        assertThrows(IOException.class, () -> parse(false, "key", "text", "Ctrl+V"));
        assertThrows(IOException.class, () -> parse(false, "type", "text", "line\n"));
        assertThrows(IOException.class, () -> parse(false, "home"));
        assertThrows(IOException.class, () -> parse(true, "secureAttention"));
    }
}
