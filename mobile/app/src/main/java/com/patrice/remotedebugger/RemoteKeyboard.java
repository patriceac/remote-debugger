package com.patrice.remotedebugger;

import android.content.Context;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.view.KeyEvent;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.InputMethodManager;
import android.view.inputmethod.TextAttribute;
import android.widget.EditText;

import org.json.JSONObject;

import java.util.function.BooleanSupplier;
import java.util.function.Consumer;

final class RemoteKeyboard extends EditText {
    // Unknown Windows text is represented by blank positions on either side of the caret.
    // This lets the IME request relative movement before any text has been typed on the phone.
    private static final String PADDING = " ".repeat(256);
    private final RemoteTextEdits edits;
    private boolean editing;
    private String before;
    private int connectionGeneration;

    RemoteKeyboard(Context context, Consumer<JSONObject> input) {
        super(context);
        edits = new RemoteTextEdits(input);
        setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                | InputType.TYPE_TEXT_FLAG_AUTO_CORRECT | InputType.TYPE_TEXT_FLAG_MULTI_LINE);
        setImeOptions(EditorInfo.IME_FLAG_NO_EXTRACT_UI | EditorInfo.IME_FLAG_NO_FULLSCREEN);
        setAlpha(0f);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO);
        addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence value, int start, int count, int after) {
                if (editing) before = value.toString();
            }
            @Override public void onTextChanged(CharSequence value, int start, int removed, int added) {
                if (editing && before != null) edits.replace(before, start, removed, value.subSequence(start, start + added).toString());
            }
            @Override public void afterTextChanged(Editable value) {}
        });
        resetContext();
        setVisibility(GONE);
    }

    void show() {
        setVisibility(VISIBLE);
        requestFocus();
        post(() -> { if (active()) manager().showSoftInput(this, InputMethodManager.SHOW_IMPLICIT); });
    }

    void hide() {
        setVisibility(GONE);
        manager().hideSoftInputFromWindow(getWindowToken(), 0);
        resetContext();
    }

    void resetContext() {
        connectionGeneration++;
        setText(PADDING + PADDING);
        setSelection(PADDING.length());
        edits.reset(PADDING.length());
        if (active()) manager().restartInput(this);
    }

    @Override public InputConnection onCreateInputConnection(EditorInfo info) {
        var editor = super.onCreateInputConnection(info);
        if (editor == null) return null;
        int generation = connectionGeneration;
        return new InputConnectionWrapper(editor, false) {
            private boolean current() { return active() && generation == connectionGeneration; }
            private boolean update(BooleanSupplier operation) { return current() && edit(operation); }

            @Override public boolean commitText(CharSequence text, int cursor) {
                return update(() -> super.commitText(text, cursor));
            }
            @Override public boolean commitText(CharSequence text, int cursor, TextAttribute attributes) {
                return update(() -> super.commitText(text, cursor, attributes));
            }
            @Override public boolean setComposingText(CharSequence text, int cursor) {
                return update(() -> super.setComposingText(text, cursor));
            }
            @Override public boolean setComposingText(CharSequence text, int cursor, TextAttribute attributes) {
                return update(() -> super.setComposingText(text, cursor, attributes));
            }
            @Override public boolean setComposingRegion(int start, int end) {
                return current() && super.setComposingRegion(start, end);
            }
            @Override public boolean setComposingRegion(int start, int end, TextAttribute attributes) {
                return current() && super.setComposingRegion(start, end, attributes);
            }
            @Override public boolean finishComposingText() { return current() && super.finishComposingText(); }
            @Override public boolean deleteSurroundingText(int before, int after) {
                return update(() -> super.deleteSurroundingText(before, after));
            }
            @Override public boolean deleteSurroundingTextInCodePoints(int before, int after) {
                return update(() -> super.deleteSurroundingTextInCodePoints(before, after));
            }
            @Override public boolean setSelection(int start, int end) {
                return update(() -> super.setSelection(start, end));
            }
            @Override public boolean replaceText(int start, int end, CharSequence text, int cursor, TextAttribute attributes) {
                return update(() -> super.replaceText(start, end, text, cursor, attributes));
            }
            @Override public boolean performContextMenuAction(int id) {
                return update(() -> super.performContextMenuAction(id));
            }
            @Override public boolean performEditorAction(int action) { return commitText("\n", 1); }
            @Override public boolean sendKeyEvent(KeyEvent event) {
                if (!current()) return false;
                return event.getAction() != KeyEvent.ACTION_DOWN || onKeyDown(event.getKeyCode(), event);
            }
        };
    }

    @Override public boolean onKeyDown(int code, KeyEvent event) {
        if (!active()) return super.onKeyDown(code, event);
        int key = switch (code) {
            case KeyEvent.KEYCODE_TAB -> 9;
            case KeyEvent.KEYCODE_ESCAPE -> 27;
            case KeyEvent.KEYCODE_DPAD_UP -> 38;
            case KeyEvent.KEYCODE_DPAD_DOWN -> 40;
            case KeyEvent.KEYCODE_MOVE_HOME -> 36;
            case KeyEvent.KEYCODE_MOVE_END -> 35;
            default -> 0;
        };
        if (key != 0) {
            edits.press(key);
            edits.flush();
            resetContext();
            return true;
        }
        if (code == KeyEvent.KEYCODE_DPAD_LEFT || code == KeyEvent.KEYCODE_DPAD_RIGHT) {
            boolean left = code == KeyEvent.KEYCODE_DPAD_LEFT;
            int position = getSelectionEnd();
            int next = position < 0 ? -1 : edits.step(getText(), position, left);
            if (next >= 0) return edit(() -> { setSelection(next); return true; });
            edits.press(left ? 37 : 39);
            edits.flush();
            resetContext();
            return true;
        }
        return edit(() -> super.onKeyDown(code, event));
    }

    @Override public boolean onTextContextMenuItem(int id) { return edit(() -> super.onTextContextMenuItem(id)); }

    private boolean edit(BooleanSupplier change) {
        if (!active()) return false;
        if (editing) return change.getAsBoolean();
        editing = true;
        try { return change.getAsBoolean(); }
        finally {
            editing = false;
            before = null;
            if (getSelectionStart() == getSelectionEnd() && getSelectionEnd() >= 0)
                edits.move(getText(), getSelectionEnd());
            edits.flush();
            if (getText().length() > 4096 && BaseInputConnection.getComposingSpanStart(getText()) < 0)
                resetContext();
        }
    }

    private boolean active() { return isFocused() && isShown(); }
    private InputMethodManager manager() { return getContext().getSystemService(InputMethodManager.class); }
}
