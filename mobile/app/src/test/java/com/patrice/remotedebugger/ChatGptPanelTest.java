package com.patrice.remotedebugger;

import android.text.InputType;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.widget.EditText;
import android.widget.ScrollView;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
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
        var panel = new ChatGptPanel(activity, ui, account, true);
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
        var panel = new ChatGptPanel(activity, ui, account, true);
        panel.accountChanged(false, false);
        assertNotNull(find(panel, "Continue with ChatGPT"));
        panel.accountChanged(true, false);
        assertEquals(ChatGptTask.Mode.ASK, account.mode(true));
        assertNull(find(panel, "Ask first"));
        assertNull(find(panel, "Using ChatGPT plan"));
        assertNull(find(panel, "Manage usage"));
        assertNull(find(panel, "Close ChatGPT"));
        var send = find(panel, activity.getString(R.string.send));
        assertEquals(activity.getString(R.string.send), send.getContentDescription());
        assertNull(find(panel, activity.getString(R.string.chatgpt_account_sharing)));
        assertTrue(panel.promptOnly());
        panel.measure(View.MeasureSpec.makeMeasureSpec(ui.dp(412), View.MeasureSpec.EXACTLY),
                View.MeasureSpec.makeMeasureSpec(ui.dp(700), View.MeasureSpec.AT_MOST));
        assertTrue(panel.getMeasuredHeight() <= ui.dp(64));
        var sent = new AtomicInteger();
        panel.showQuestion("Check my network settings");
        panel.step("", null, null);
        assertEquals(activity.getString(R.string.chatgpt_stop), send.getContentDescription());
        assertFalse(panel.promptOnly());
        assertNotNull(find(panel, "Check my network settings"));
        panel.step("I’ll open Network & internet.", new ChatGptAction("click", Wire.json(), "", 42, 26, -1, -1, false),
                sent::incrementAndGet);
        assertEquals(0, sent.get());
        var stops = new ArrayList<View>();
        panel.findViewsWithText(stops, activity.getString(R.string.chatgpt_stop),
                View.FIND_VIEWS_WITH_TEXT | View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION);
        assertEquals(java.util.List.of(send), stops);
        assertTrue(find(panel, "Allow click").performClick());
        assertEquals(1, sent.get());
        EditText prompt = ReflectionHelpers.getField(panel, "prompt");
        prompt.setText("My next question");
        assertTrue(send.performClick());
        panel.finish("", R.string.chatgpt_stopped);
        assertNull(find(panel, "Allow click"));
        assertEquals(activity.getString(R.string.send), send.getContentDescription());
        assertEquals("My next question", prompt.getText().toString());
    }

    @Test public void explanationsStayReadableThroughScreenChecksAndTheFinalReply() {
        var activity = Robolectric.buildActivity(MainActivity.class).get();
        var ui = new MobileUi(activity);
        var account = new ChatGptAccount(activity, ui, new ChatGptAuth(activity), () -> {});
        var panel = new ChatGptPanel(activity, ui, account, true);
        panel.accountChanged(true, false);
        ScrollView scroll = ReflectionHelpers.getField(panel, "scroll");
        Runnable layout = () -> {
            panel.measure(View.MeasureSpec.makeMeasureSpec(ui.dp(320), View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(ui.dp(700), View.MeasureSpec.AT_MOST));
            panel.layout(0, 0, panel.getMeasuredWidth(), panel.getMeasuredHeight());
        };
        panel.showQuestion("Find the latest bill in Downloads");
        var click = new ChatGptAction("click", Wire.json(), "", 42, 26, -1, -1, false);
        panel.step("Opening Downloads", click, null);
        panel.step("", null, null);
        layout.run();
        assertNotNull(find(panel, "Opening Downloads"));
        assertTrue(scroll.getScrollY() >= find(panel, "Find the latest bill").getBottom());
        scroll.scrollTo(0, 0);
        panel.step("Reading the bill", click, null);
        layout.run();
        assertEquals(0, scroll.getScrollY());
        scroll.scrollTo(0, scroll.getChildAt(0).getHeight());
        panel.finish("The bill is due on Monday.\n" + "More details\n".repeat(20), 0);
        layout.run();
        assertNotNull(find(panel, "Opening Downloads"));
        assertNotNull(find(panel, "Reading the bill"));
        var answer = find(panel, "The bill is due");
        int top = ((View) answer.getParent()).getTop() + answer.getTop() - scroll.getScrollY();
        assertTrue(top >= 0 && top <= ui.dp(17));
    }

    @Test public void choiceSurvivesReopeningAndViewOnlyReceiversDoNotOverwriteIt() {
        var activity = Robolectric.buildActivity(MainActivity.class).get();
        var ui = new MobileUi(activity);
        var account = new ChatGptAccount(activity, ui, new ChatGptAuth(activity), () -> {});
        var panel = new ChatGptPanel(activity, ui, account, true);
        panel.accountChanged(true, false);
        assertTrue(find(panel, "ChatGPT settings").performClick());
        selectOption("Remote control");
        selectOption("Auto");
        assertNull(find(panel, "Auto"));
        assertEquals(ChatGptTask.Mode.AUTO, account.mode(true));
        var locked = new ChatGptPanel(activity, ui, account, false);
        locked.accountChanged(true, false);
        assertTrue(find(locked, "ChatGPT settings").performClick());
        assertNotNull(find(settings(), "View only"));
        assertNull(find(settings(), "Auto"));
        assertEquals(ChatGptTask.Mode.VIEW, account.mode(false));
        ShadowDialog.getLatestDialog().dismiss();
        var next = new ChatGptAccount(activity, ui, new ChatGptAuth(activity), () -> {});
        assertEquals(ChatGptTask.Mode.AUTO, next.mode(true));
        next.show();
        assertNotNull(find(settings(), "Auto"));
        selectOption("Remote control");
        selectOption("Ask first");
        assertEquals(ChatGptTask.Mode.ASK, account.mode(true));
    }

    private View settings() {
        return ((MobileUi.Sheet) ShadowDialog.getLatestDialog()).content;
    }

    private void selectOption(String label) {
        View row = find(settings(), label);
        while (!row.isClickable()) row = (View) row.getParent();
        assertTrue(row.performClick());
    }

    private View find(View view, String text) {
        var matches = new ArrayList<View>();
        view.findViewsWithText(matches, text, View.FIND_VIEWS_WITH_TEXT | View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION);
        return matches.isEmpty() ? null : matches.get(0);
    }

}
