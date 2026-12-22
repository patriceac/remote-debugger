package com.patrice.remotedebugger;

import android.text.InputType;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.widget.EditText;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.ArrayList;
import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, qualifiers = "en-rUS-w412dp-h892dp-xhdpi")
public class ChatGptPanelTest {
    @Test public void promptAcceptsDictatedPhrasesAndKeepsTheSendKey() {
        var activity = Robolectric.buildActivity(MainActivity.class).get();
        var ui = new MobileUi(activity);
        var account = new ChatGptAccount(activity, ui, new ChatGptAuth(activity), () -> {});
        var panel = new ChatGptPanel(activity, ui, account, true, () -> {});
        panel.accountChanged(true, false);
        EditText prompt = ReflectionHelpers.getField(panel, "prompt");
        var info = new EditorInfo();
        var ime = prompt.onCreateInputConnection(info);
        assertEquals(0, info.imeOptions & (EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING | EditorInfo.IME_FLAG_NO_ENTER_ACTION));
        assertEquals(EditorInfo.IME_ACTION_SEND, info.imeOptions & EditorInfo.IME_MASK_ACTION);
        assertTrue((info.inputType & InputType.TYPE_TEXT_FLAG_AUTO_CORRECT) != 0);
        assertTrue(ime.setComposingText("Ouvre", 1));
        assertTrue(ime.commitText("Ouvre les paramètres.", 1));
        assertEquals("Ouvre les paramètres.", prompt.getText().toString());
    }

    @Test public void askFirstIsDefaultAndOnlyTheApprovalButtonAuthorizesAnAction() {
        var activity = Robolectric.buildActivity(MainActivity.class).get();
        var ui = new MobileUi(activity);
        var account = new ChatGptAccount(activity, ui, new ChatGptAuth(activity), () -> {});
        var panel = new ChatGptPanel(activity, ui, account, true, () -> {});
        panel.accountChanged(false, false);
        assertNotNull(find(panel, "Continue with ChatGPT"));
        panel.accountChanged(true, false);
        assertNotNull(find(panel, "Ask first"));
        assertNull(find(panel, "Using ChatGPT plan"));
        assertNull(find(panel, "Manage usage"));
        assertNull(find(panel, activity.getString(R.string.chatgpt_account_sharing)));
        assertTrue(panel.promptOnly());
        panel.measure(View.MeasureSpec.makeMeasureSpec(ui.dp(412), View.MeasureSpec.EXACTLY),
                View.MeasureSpec.makeMeasureSpec(ui.dp(700), View.MeasureSpec.AT_MOST));
        assertTrue(panel.getMeasuredHeight() <= ui.dp(120));
        var sent = new AtomicInteger();
        panel.showQuestion("Check my network settings");
        assertFalse(panel.promptOnly());
        assertNotNull(find(panel, "Check my network settings"));
        panel.step("I’ll open Network & internet.", new ChatGptAction("click", Wire.json(), "", 42, 26, -1, -1, false),
                sent::incrementAndGet);
        assertEquals(0, sent.get());
        assertNotNull(find(panel, "Stop"));
        assertTrue(find(panel, "Allow click").performClick());
        assertEquals(1, sent.get());
        panel.finish("Done", 0);
        assertNull(find(panel, "Allow click"));
    }

    @Test public void choiceSurvivesReopeningAndViewOnlyReceiversDoNotOverwriteIt() {
        var activity = Robolectric.buildActivity(MainActivity.class).get();
        var ui = new MobileUi(activity);
        var account = new ChatGptAccount(activity, ui, new ChatGptAuth(activity), () -> {});
        var panel = new ChatGptPanel(activity, ui, account, true, () -> {});
        panel.choose(ChatGptTask.Mode.AUTO);
        var locked = new ChatGptPanel(activity, ui, account, false, () -> {});
        locked.accountChanged(true, false);
        assertNotNull(find(locked, "View only"));
        assertNull(find(locked, "Ask first"));
        locked.choose(ChatGptTask.Mode.VIEW);
        var next = new ChatGptPanel(activity, ui, account, true, () -> {});
        next.accountChanged(true, false);
        assertNotNull(find(next, "Auto"));
        next.choose(ChatGptTask.Mode.VIEW);
        panel.accountChanged(true, false);
        assertNotNull(find(panel, "View only"));
        next.choose(ChatGptTask.Mode.ASK);
        panel.accountChanged(true, false);
        assertNotNull(find(panel, "Ask first"));
    }

    private View find(View view, String text) {
        var matches = new ArrayList<View>();
        view.findViewsWithText(matches, text, View.FIND_VIEWS_WITH_TEXT);
        return matches.isEmpty() ? null : matches.get(0);
    }

}
