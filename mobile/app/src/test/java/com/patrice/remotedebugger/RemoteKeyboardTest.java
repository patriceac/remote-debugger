package com.patrice.remotedebugger;

import android.app.Activity;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

import org.json.JSONObject;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.List;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
public class RemoteKeyboardTest {
    private final List<JSONObject> sent = new ArrayList<>();
    private InputConnection ime;

    @Before public void setUp() {
        var activity = Robolectric.buildActivity(Activity.class).setup().get();
        var keyboard = new RemoteKeyboard(activity, sent::add);
        activity.setContentView(keyboard);
        assertTrue(keyboard.requestFocus());
        ime = keyboard.onCreateInputConnection(new EditorInfo());
    }

    @Test public void commitsCharactersImmediatelyAndSendsBackspaceAndEnter() throws Exception {
        ime.commitText("a", 1);
        assertEquals("a", sent.get(0).getString("text"));
        ime.commitText("é", 1, null);
        assertEquals("é", sent.get(1).getString("text"));
        assertTrue(ime.deleteSurroundingTextInCodePoints(1, 0));
        assertTrue(ime.performEditorAction(EditorInfo.IME_ACTION_NONE));
        assertPress(2, 8);
        assertPress(3, 13);
        assertEquals(4, sent.size());
    }

    @Test public void sendsComposedTextOnceWhenItIsFinal() throws Exception {
        ime.setComposingText("e", 1);
        ime.setComposingText("é", 1);
        assertTrue(sent.isEmpty());
        ime.commitText("é", 1);
        ime.finishComposingText();
        assertEquals(1, sent.size());
        assertEquals("é", sent.get(0).getString("text"));

        ime.setComposingText("à", 1);
        ime.finishComposingText();
        assertEquals(2, sent.size());
        assertEquals("à", sent.get(1).getString("text"));
    }

    private void assertPress(int index, int key) throws Exception {
        var events = sent.get(index).getJSONArray("events");
        assertEquals(2, events.length());
        assertEquals("keyDown", events.getJSONObject(0).getString("kind"));
        assertEquals(key, events.getJSONObject(0).getInt("virtualKey"));
        assertEquals("keyUp", events.getJSONObject(1).getString("kind"));
        assertEquals(key, events.getJSONObject(1).getInt("virtualKey"));
    }
}
