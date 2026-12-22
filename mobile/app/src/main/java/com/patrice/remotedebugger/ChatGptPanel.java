package com.patrice.remotedebugger;

import android.graphics.Typeface;
import android.text.InputFilter;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import org.json.JSONArray;

import static com.patrice.remotedebugger.MobileUi.*;

/** Lives only while the user has the assistant open on this remote session. */
final class ChatGptPanel extends LinearLayout implements ChatGptTask.Listener {
    private final MainActivity activity;
    private final MobileUi ui;
    private final ChatGptAccount account;
    private final boolean canControl;
    private final LinearLayout messages, actions, composer;
    private final ScrollView scroll;
    private final TextView connect;
    private LinearLayout replies;
    private TextView status;
    private final EditText prompt;
    private final FrameLayout send;
    private final View arrow, stop;
    private final JSONArray history = new JSONArray();
    private boolean connected, running, temporary, follow, reveal;
    private String question;

    ChatGptPanel(MainActivity activity, MobileUi ui, ChatGptAccount account, boolean canControl) {
        super(activity);
        this.activity = activity;
        this.ui = ui;
        this.account = account;
        this.canControl = canControl;
        setOrientation(VERTICAL);
        setBackgroundColor(BAR);
        ui.divider(this);
        messages = ui.column();
        messages.setPadding(dp(17), dp(17), dp(15), 0);
        scroll = new ScrollView(activity) {
            @Override protected void onMeasure(int width, int height) {
                super.onMeasure(width, height);
                // In the compact panel only this turn's replies need space. Scroll up for the prompt.
                if (replies != null && MeasureSpec.getMode(height) != MeasureSpec.EXACTLY)
                    setMeasuredDimension(getMeasuredWidth(), Math.min(getMeasuredHeight(), replies.getMeasuredHeight()));
            }
        };
        scroll.setVerticalScrollBarEnabled(false);
        scroll.setOnScrollChangeListener((v, x, y, oldX, oldY) -> {
            if (y + scroll.getHeight() >= messages.getHeight() - dp(4)) follow = true;
            else if (y < oldY && !reveal) follow = false;
        });
        scroll.addView(messages, new ScrollView.LayoutParams(FILL, WRAP));
        addView(scroll, new LayoutParams(FILL, 0, 1));
        actions = ui.row();
        addView(actions, inset(WRAP, 16, 7, 5));

        var bar = ui.row();
        bar.setPadding(dp(4), 0, dp(12), 0);
        bar.addView(ui.iconButton("ChatGPT", s(R.string.chatgpt_account_settings), () -> {
            hideIme();
            activity.stopChatGpt();
            account.show(canControl);
        }), new LayoutParams(dp(48), dp(48)));
        connect = ui.button("", () -> {
            if (account.pending()) account.cancel();
            else account.connect();
        });
        bar.addView(connect, new LayoutParams(0, dp(44), 1));
        composer = ui.row();
        composer.setBackground(ui.shape(BACK, 0xff565c65, 24));
        prompt = new EditText(activity);
        prompt.setBackground(null);
        prompt.setHint(R.string.chatgpt_prompt);
        prompt.setHintTextColor(MUTED);
        prompt.setTextColor(TEXT);
        prompt.setTextSize(14);
        prompt.setSingleLine();
        prompt.setPadding(dp(16), 0, 0, 0);
        prompt.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                | InputType.TYPE_TEXT_FLAG_AUTO_CORRECT);
        prompt.setFilters(new InputFilter[] { new InputFilter.LengthFilter(4000) });
        prompt.setImeOptions(EditorInfo.IME_ACTION_SEND | EditorInfo.IME_FLAG_NO_EXTRACT_UI |
                EditorInfo.IME_FLAG_NO_FULLSCREEN);
        prompt.setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO);
        prompt.setOnEditorActionListener((v, id, key) -> {
            if (id != EditorInfo.IME_ACTION_SEND) return false;
            submit();
            return true;
        });
        composer.addView(prompt, new LayoutParams(0, FILL, 1));
        send = new FrameLayout(activity);
        var circle = new FrameLayout(activity);
        circle.setBackground(ui.shape(0xff70bcff, 0, 20));
        arrow = ui.icon("Send up", BACK);
        stop = new View(activity);
        stop.setBackground(ui.shape(BACK, 0, 2));
        circle.addView(arrow, new FrameLayout.LayoutParams(dp(18), dp(18), Gravity.CENTER));
        circle.addView(stop, new FrameLayout.LayoutParams(dp(11), dp(11), Gravity.CENTER));
        send.addView(circle, new FrameLayout.LayoutParams(dp(28), dp(28), Gravity.CENTER));
        ui.action(send, () -> {
            if (running) activity.stopChatGpt();
            else submit();
        });
        composer.addView(send, new LayoutParams(dp(48), FILL));
        bar.addView(composer, new LayoutParams(0, dp(40), 1));
        addView(bar, new LayoutParams(FILL, dp(61)));
    }

    private void setRunning(boolean active) {
        running = active;
        arrow.setVisibility(active ? GONE : VISIBLE);
        stop.setVisibility(active ? VISIBLE : GONE);
        send.setContentDescription(s(active ? R.string.chatgpt_stop : R.string.send));
    }

    private int dp(int size) { return ui.dp(size); }
    private String s(int id) { return activity.getString(id); }
    private LayoutParams inset(int h, int sides, int top, int bottom) {
        var spec = new LayoutParams(FILL, h < 0 ? h : dp(h));
        spec.setMargins(dp(sides), dp(top), dp(sides), dp(bottom));
        return spec;
    }

    boolean promptOnly() { return scroll.getVisibility() == GONE; }

    @Override protected void onMeasure(int width, int height) {
        if (MeasureSpec.getMode(height) == MeasureSpec.AT_MOST) {
            int available = MeasureSpec.getSize(height);
            int limit = Math.min(dp(308), Math.max(dp(202), available * 2 / 3));
            height = MeasureSpec.makeMeasureSpec(Math.min(available, limit), MeasureSpec.AT_MOST);
        }
        super.onMeasure(width, height);
    }

    void accountChanged(boolean signedIn, boolean pending) {
        connected = signedIn && !pending;
        setRunning(false);
        while (history.length() > 0) history.remove(0);
        prompt.setText("");
        messages.removeAllViews();
        replies = null;
        status = null;
        reveal = false;
        actions.removeAllViews();
        scroll.setVisibility(connected ? GONE : VISIBLE);
        actions.setVisibility(GONE);
        composer.setVisibility(connected ? VISIBLE : GONE);
        connect.setVisibility(connected ? GONE : VISIBLE);
        if (!connected) {
            messages.addView(ui.text(s(pending ? R.string.chatgpt_account_waiting : R.string.chatgpt_account_sharing), 15, TEXT, false));
            connect.setText(pending ? R.string.cancel : R.string.chatgpt_connect);
        }
        requestLayout();
    }

    void hideIme() {
        if (prompt.hasFocus()) {
            activity.getSystemService(InputMethodManager.class).hideSoftInputFromWindow(getWindowToken(), 0);
            prompt.clearFocus();
        }
    }

    private void submit() {
        String text = prompt.getText().toString().trim();
        if (text.isEmpty() || !connected || running) return;
        hideIme();
        prompt.setText("");
        showQuestion(text);
        activity.askChatGpt(text, account.mode(canControl), history, this);
    }

    void showQuestion(String text) {
        question = text;
        setRunning(true);
        scroll.setVisibility(VISIBLE);
        if (messages.getChildCount() != 0) ui.space(messages, 20);
        var user = ui.text(text, 16, TEXT, false);
        user.setTextSize(15.5f);
        user.setBackground(ui.shape(0xff294563, 0, 10));
        user.setPadding(dp(14), dp(10), dp(14), dp(10));
        LayoutParams bubble = new LayoutParams(WRAP, WRAP);
        bubble.leftMargin = dp(25);
        bubble.gravity = Gravity.END;
        messages.addView(user, bubble);
        replies = ui.column();
        replies.setPadding(0, dp(17), 0, dp(3));
        replies.setMinimumHeight(dp(60));
        messages.addView(replies);
        status = null;
        reveal = false;
        follow = true;
    }

    @Override public void step(String text, ChatGptAction action, Runnable approve) {
        String explanation = text.isBlank() ? s(action == null ? R.string.chatgpt_looking : R.string.chatgpt_next) : text;
        if (action != null && !action.text().isEmpty())
            explanation += "\n" + activity.getString(action.kind().equals("key") ? R.string.chatgpt_key : R.string.chatgpt_type, action.text());
        if (approve != null) follow = true;
        if (action != null || !text.isBlank() || status == null || temporary)
            reply(explanation, action == null);
        actions.removeAllViews();
        actions.setVisibility(approve == null ? GONE : VISIBLE);
        if (approve != null) button(approval(action.kind()), approve);
    }

    @Override public void finish(String answer, int error) {
        setRunning(false);
        actions.removeAllViews();
        if (error == 0) {
            history.put(Wire.json("role", "user", "content", question));
            history.put(Wire.json("role", "assistant", "content", answer));
            while (history.length() > 6) history.remove(0);
        } else if (error == R.string.chatgpt_limit) {
            button(R.string.chatgpt_usage, account::usage);
        } else if (error == R.string.chatgpt_sign_again || error == R.string.chatgpt_denied) {
            button(R.string.chatgpt_connect, account::connect);
        }
        reply(error == 0 ? answer : s(error), false);
        if (error != 0) status.setTextColor(MUTED);
        actions.setVisibility(actions.getChildCount() == 0 ? GONE : VISIBLE);
    }

    private void reply(String text, boolean placeholder) {
        // Approval can repeat the same explanation. Only replace temporary progress text.
        if (status != null && !temporary && status.getText().toString().equals(text)) return;
        if (status == null || !temporary) {
            if (status != null) ui.space(replies, 17);
            status = ui.text("", 16, TEXT, false);
            status.setAccessibilityLiveRegion(ACCESSIBILITY_LIVE_REGION_POLITE);
            replies.addView(status);
        }
        temporary = placeholder;
        status.setTextColor(placeholder ? MUTED : TEXT);
        status.setText(text);
        reveal = follow;
        requestLayout();
    }

    @Override protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        super.onLayout(changed, left, top, right, bottom);
        if (reveal) {
            scroll.scrollTo(0, replies.getTop() + status.getTop() - dp(17));
            reveal = false;
        }
    }

    private void button(int label, Runnable click) {
        var button = ui.text(s(label), 17, BACK, true);
        button.setGravity(Gravity.CENTER);
        button.setTypeface(Typeface.DEFAULT_BOLD);
        button.setBackground(ui.shape(0xff70bcff, 0, 9));
        button.setMinHeight(dp(46));
        button.setPadding(dp(4), dp(4), dp(4), dp(4));
        ui.action(button, click);
        actions.addView(button, new LayoutParams(FILL, WRAP));
    }

    private static int approval(String kind) {
        return switch (kind) {
            case "click" -> R.string.chatgpt_allow_click;
            case "double_click" -> R.string.chatgpt_allow_double;
            case "right_click" -> R.string.chatgpt_allow_right;
            case "tap" -> R.string.chatgpt_allow_tap;
            case "long_press" -> R.string.chatgpt_allow_hold;
            case "swipe" -> R.string.chatgpt_allow_swipe;
            case "scroll_up" -> R.string.scroll_up;
            case "scroll_down" -> R.string.scroll_down;
            case "type" -> R.string.chatgpt_allow_type;
            case "key" -> R.string.chatgpt_allow_key;
            case "home" -> R.string.home;
            case "overview" -> R.string.tasks;
            case "back" -> R.string.back;
            default -> throw new IllegalArgumentException();
        };
    }
}
