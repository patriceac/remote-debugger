package com.patrice.remotedebugger;

import android.content.SharedPreferences;
import android.text.Editable;
import android.text.InputFilter;
import android.text.InputType;
import android.text.TextWatcher;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;

import org.json.JSONObject;

import java.util.function.Consumer;

import static com.patrice.remotedebugger.MobileUi.*;

final class KeyboardPanel extends LinearLayout {
    interface DraftSender { boolean queue(String text, Runnable delivered); }

    private final MobileUi ui;
    private final SharedPreferences preferences;
    private final DraftSender sender;
    private final RemoteKeyboard live;
    private final EditText draft;
    private final TextView liveMode, composeMode, send;
    private boolean composing;
    private Object pending;

    KeyboardPanel(MobileUi ui, SharedPreferences preferences, Consumer<JSONObject> input, DraftSender sender) {
        super(ui.context);
        this.ui = ui;
        this.preferences = preferences;
        this.sender = sender;
        setOrientation(VERTICAL);
        setPadding(ui.dp(10), ui.dp(8), ui.dp(10), ui.dp(8));
        setBackgroundColor(BAR);

        var modes = ui.row();
        liveMode = ui.button("Live", () -> choose(false));
        composeMode = ui.button("Compose", () -> choose(true));
        modes.addView(liveMode, new LayoutParams(ui.dp(61), ui.dp(32)));
        modes.addView(composeMode, new LayoutParams(ui.dp(85), ui.dp(32)));
        addView(modes, new LayoutParams(FILL, WRAP));

        var fields = ui.row();
        live = new RemoteKeyboard(ui.context, input);
        draft = new EditText(ui.context);
        draft.setHint("Type, swipe, or dictate");
        draft.setSingleLine(true);
        draft.setRawInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                | InputType.TYPE_TEXT_FLAG_AUTO_CORRECT);
        draft.setImeOptions(EditorInfo.IME_ACTION_DONE | EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        draft.setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO);
        draft.setFilters(new InputFilter[] { new InputFilter.LengthFilter(RemoteKeyboard.MAX_TEXT_LENGTH) });
        for (var field : new EditText[] { live, draft }) {
            field.setTextSize(16);
            field.setTextColor(TEXT);
            field.setHintTextColor(MUTED);
            field.setBackground(ui.shape(BACK, MUTED, 7));
            field.setPadding(ui.dp(10), 0, ui.dp(10), 0);
            fields.addView(field, new LayoutParams(0, ui.dp(42), 1));
        }
        send = ui.button("Send", this::sendDraft);
        var sendSpec = new LayoutParams(ui.dp(66), ui.dp(42));
        sendSpec.leftMargin = ui.dp(8);
        fields.addView(send, sendSpec);
        var fieldSpec = new LayoutParams(FILL, WRAP);
        fieldSpec.topMargin = ui.dp(7);
        addView(fields, fieldSpec);

        draft.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence value, int start, int count, int after) {}
            @Override public void onTextChanged(CharSequence value, int start, int before, int count) { updateSend(); }
            @Override public void afterTextChanged(Editable value) {}
        });
        composing = preferences.getBoolean("keyboard-compose", false);
        updateMode();
        setVisibility(GONE);
    }

    void show() {
        setVisibility(VISIBLE);
        focusEditor();
    }

    void hide() {
        setVisibility(GONE);
        getContext().getSystemService(InputMethodManager.class).hideSoftInputFromWindow(getWindowToken(), 0);
        live.getText().clear();
    }

    void cancelSend() {
        pending = null;
        updateSend();
    }

    private void choose(boolean compose) {
        if (compose == composing) return;
        composing = compose;
        preferences.edit().putBoolean("keyboard-compose", compose).apply();
        updateMode();
        focusEditor();
    }

    private void updateMode() {
        styleMode(liveMode, !composing);
        styleMode(composeMode, composing);
        live.setVisibility(composing ? GONE : VISIBLE);
        draft.setVisibility(composing ? VISIBLE : GONE);
        send.setVisibility(composing ? VISIBLE : GONE);
        updateSend();
    }

    private void styleMode(TextView mode, boolean selected) {
        mode.setTextSize(14);
        mode.setPadding(ui.dp(8), 0, ui.dp(8), 0);
        mode.setTextColor(selected ? BACK : TEXT);
        mode.setBackground(ui.shape(selected ? BLUE : BAR, selected ? 0 : EDGE, 7));
        mode.setSelected(selected);
    }

    private void focusEditor() {
        EditText field = composing ? draft : live;
        field.requestFocus();
        field.post(() -> {
            if (field.isFocused() && field.isShown())
                getContext().getSystemService(InputMethodManager.class).showSoftInput(field, InputMethodManager.SHOW_IMPLICIT);
        });
    }

    private void updateSend() {
        boolean enabled = composing && pending == null && draft.length() > 0;
        send.setEnabled(enabled);
        send.setAlpha(enabled ? 1f : .45f);
    }

    private void sendDraft() {
        if (!send.isEnabled()) return;
        String text = draft.getText().toString();
        Object attempt = new Object();
        pending = attempt;
        updateSend();
        if (!sender.queue(text, () -> {
            if (pending != attempt) return;
            if (text.contentEquals(draft.getText())) draft.getText().clear();
            cancelSend();
        })) cancelSend();
    }
}
