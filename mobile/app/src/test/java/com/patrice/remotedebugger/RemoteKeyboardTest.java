package com.patrice.remotedebugger;

import android.app.Activity;
import android.view.KeyEvent;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

import org.json.JSONObject;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
public class RemoteKeyboardTest {
    private final List<JSONObject> sent = new ArrayList<>();
    private RemoteKeyboard keyboard;
    private InputConnection ime;
    private int initialCaret;

    @Before public void setUp() {
        var activity = Robolectric.buildActivity(Activity.class).setup().get();
        keyboard = new RemoteKeyboard(activity, sent::add);
        activity.setContentView(keyboard);
        keyboard.show();
        assertTrue(keyboard.requestFocus());
        var editor = new EditorInfo();
        ime = keyboard.onCreateInputConnection(editor);
        initialCaret = editor.initialSelStart;
    }

    @Test public void commitsCharactersImmediatelyAndSendsBackspaceAndEnter() throws Exception {
        ime.commitText("a", 1);
        assertEquals("a", sent.get(0).getString("text"));
        ime.commitText("é", 1, null);
        assertEquals("é", sent.get(1).getString("text"));
        assertTrue(ime.deleteSurroundingTextInCodePoints(1, 0));
        assertTrue(ime.performEditorAction(EditorInfo.IME_ACTION_NONE));
        assertKeys(sent.get(2), 8);
        assertKeys(sent.get(3), 13);
        assertEquals(4, sent.size());
    }

    @Test public void mirrorsCompositionAndCommittedPhrasesWithoutDuplicatingText() throws Exception {
        ime.setComposingText("e", 1);
        assertEquals("e", sent.get(0).getString("text"));
        ime.setComposingText("é", 1);
        var correction = sent.get(1).getJSONArray("events");
        assertEquals(8, correction.getJSONObject(0).getInt("virtualKey"));
        assertEquals("é", correction.getJSONObject(2).getString("text"));
        ime.commitText("é", 1);
        ime.finishComposingText();
        assertEquals(2, sent.size());

        ime.commitText(" changes from the phone", 1);
        assertEquals(" changes from the phone", sent.get(2).getString("text"));
    }

    @Test public void translatesImeCaretMovesBeforeAnyPhoneTyping() throws Exception {
        assertTrue(ime.setSelection(initialCaret - 3, initialCaret - 3));
        assertKeys(sent.get(0), 37, 37, 37);
        assertTrue(ime.setSelection(initialCaret - 1, initialCaret - 1));
        assertKeys(sent.get(1), 39, 39);
        ime.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_RIGHT));
        assertKeys(sent.get(2), 39);
        assertEquals(3, sent.size());
    }

    @Test public void ignoresEditsFromAnInputConnectionAfterTheTargetChanges() throws Exception {
        keyboard.resetContext();
        assertFalse(ime.commitText("old target", 1));
        assertTrue(sent.isEmpty());
        keyboard.onCreateInputConnection(new EditorInfo()).commitText("new target", 1);
        assertEquals("new target", sent.get(0).getString("text"));
    }

    @Test public void pastesWithCtrlVOnlyAfterTheClipboardWriteSucceeds() throws Exception {
        assertThrows(IOException.class, () -> RemoteTextEdits.pasteAfterWrite(Wire.json("applied", false)));
        var paste = RemoteTextEdits.pasteAfterWrite(Wire.json("applied", true));
        assertEquals("batch", paste.getString("kind"));
        var events = paste.getJSONArray("events");
        int[] keys = {17, 86, 86, 17};
        assertEquals(keys.length, events.length());
        for (int i = 0; i < keys.length; i++) {
            assertEquals(i < 2 ? "keyDown" : "keyUp", events.getJSONObject(i).getString("kind"));
            assertEquals(keys[i], events.getJSONObject(i).getInt("virtualKey"));
        }
    }

    private static void assertKeys(JSONObject message, int... keys) throws Exception {
        var events = message.getJSONArray("events");
        assertEquals(keys.length * 2, events.length());
        for (int i = 0; i < keys.length; i++) {
            var down = events.getJSONObject(i * 2);
            var up = events.getJSONObject(i * 2 + 1);
            assertEquals("keyDown", down.getString("kind"));
            assertEquals(keys[i], down.getInt("virtualKey"));
            assertEquals("keyUp", up.getString("kind"));
            assertEquals(keys[i], up.getInt("virtualKey"));
        }
    }
}
