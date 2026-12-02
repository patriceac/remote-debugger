package com.patrice.remotedebugger;

import android.app.Activity;
import android.content.Context;
import android.text.InputType;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.widget.EditText;

import org.json.JSONObject;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.List;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
public class KeyboardPanelTest {
    @Test public void composeKeepsKeyboardTextLocalUntilSendAndClearsAfterDelivery() {
        var activity = Robolectric.buildActivity(Activity.class).setup().get();
        var preferences = activity.getSharedPreferences("keyboard", Context.MODE_PRIVATE);
        var liveInput = new ArrayList<JSONObject>();
        var sent = new ArrayList<String>();
        var receipts = new ArrayList<Runnable>();
        var panel = new KeyboardPanel(new MobileUi(activity), preferences, liveInput::add, (text, delivered) -> {
            sent.add(text);
            receipts.add(delivered);
            return true;
        });
        activity.setContentView(panel);
        panel.show();
        control(panel, "Compose").performClick();

        var editor = (EditText) panel.findFocus();
        var info = new EditorInfo();
        var ime = editor.onCreateInputConnection(info);
        assertEquals(InputType.TYPE_TEXT_VARIATION_NORMAL, info.inputType & InputType.TYPE_MASK_VARIATION);
        ime.setComposingText("The next", 1);
        ime.commitText("The next step", 1);
        ime.commitText(" is to review the changes.", 1);
        assertTrue(sent.isEmpty());
        assertTrue(liveInput.isEmpty());

        var send = control(panel, "Send");
        assertTrue(send.isEnabled());
        send.performClick();
        assertEquals(List.of("The next step is to review the changes."), sent);
        assertFalse(send.isEnabled());
        assertEquals(sent.get(0), editor.getText().toString());
        receipts.get(0).run();
        assertEquals("", editor.getText().toString());
    }

    private static View control(KeyboardPanel panel, String label) {
        var controls = new ArrayList<View>();
        panel.findViewsWithText(controls, label, View.FIND_VIEWS_WITH_TEXT);
        assertEquals(1, controls.size());
        return controls.get(0);
    }
}
