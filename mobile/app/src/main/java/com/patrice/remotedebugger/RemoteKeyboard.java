package com.patrice.remotedebugger;

import android.content.ClipboardManager;
import android.content.Context;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.TextAttribute;
import android.widget.EditText;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.function.Consumer;

final class RemoteKeyboard extends EditText {
    private static final int BACKSPACE = 8, ENTER = 13, DELETE = 46;
    private static final int MAX_TEXT_LENGTH = 8192;
    private final Consumer<JSONObject> input;

    RemoteKeyboard(Context context, Consumer<JSONObject> input) {
        super(context);
        this.input = input;
        setHint("Type on PC");
        setTextSize(16);
        setSingleLine(true);
        // Ask the IME for direct, visible typing without prediction or learning.
        setRawInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        setImeOptions(EditorInfo.IME_FLAG_NO_ENTER_ACTION | EditorInfo.IME_FLAG_NO_EXTRACT_UI
                | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO);
    }

    @Override public InputConnection onCreateInputConnection(EditorInfo info) {
        var editor = super.onCreateInputConnection(info);
        if (editor == null) return null;
        return new InputConnectionWrapper(editor, false) {
            @Override public boolean commitText(CharSequence text, int cursor) {
                super.finishComposingText();
                getText().clear();
                type(text);
                return true;
            }

            @Override public boolean commitText(CharSequence text, int cursor, TextAttribute attributes) {
                return commitText(text, cursor);
            }

            @Override public boolean finishComposingText() {
                var buffer = getText();
                int start = BaseInputConnection.getComposingSpanStart(buffer);
                int end = BaseInputConnection.getComposingSpanEnd(buffer);
                String composition = start >= 0 && end > start ? buffer.subSequence(start, end).toString() : "";
                boolean finished = super.finishComposingText();
                buffer.clear();
                type(composition);
                return finished;
            }

            @Override public boolean deleteSurroundingText(int before, int after) {
                if (getText().length() > 0) return super.deleteSurroundingText(before, after);
                return deleteRemote(before, after);
            }

            @Override public boolean deleteSurroundingTextInCodePoints(int before, int after) {
                if (getText().length() > 0) return super.deleteSurroundingTextInCodePoints(before, after);
                return deleteRemote(before, after);
            }

            @Override public boolean performEditorAction(int action) {
                finishComposingText();
                return press(ENTER, 1);
            }
        };
    }

    @Override public boolean onKeyDown(int keyCode, KeyEvent event) {
        int key = switch (keyCode) {
            case KeyEvent.KEYCODE_DEL -> BACKSPACE;
            case KeyEvent.KEYCODE_FORWARD_DEL -> DELETE;
            case KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> ENTER;
            case KeyEvent.KEYCODE_TAB -> 9;
            case KeyEvent.KEYCODE_ESCAPE -> 27;
            case KeyEvent.KEYCODE_DPAD_LEFT -> 37;
            case KeyEvent.KEYCODE_DPAD_UP -> 38;
            case KeyEvent.KEYCODE_DPAD_RIGHT -> 39;
            case KeyEvent.KEYCODE_DPAD_DOWN -> 40;
            default -> 0;
        };
        if (getText().length() == 0 && key != 0 && press(key, 1)) return true;
        int character = event.getUnicodeChar();
        if (Character.isValidCodePoint(character) && !Character.isISOControl(character)
                && type(new String(Character.toChars(character)))) return true;
        return super.onKeyDown(keyCode, event);
    }

    @Override public boolean onTextContextMenuItem(int id) {
        if (id != android.R.id.paste && id != android.R.id.pasteAsPlainText) return super.onTextContextMenuItem(id);
        var clip = getContext().getSystemService(ClipboardManager.class).getPrimaryClip();
        if (clip == null) return false;
        for (int i = 0; i < clip.getItemCount(); i++) type(clip.getItemAt(i).coerceToText(getContext()));
        return true;
    }

    private boolean type(CharSequence text) {
        if (!active() || text == null || text.length() == 0) return false;
        String value = text.toString();
        if (value.equals("\n") || value.equals("\r")) return press(ENTER, 1);
        for (int start = 0, end; start < value.length(); start = end) {
            end = Math.min(value.length(), start + MAX_TEXT_LENGTH);
            if (end < value.length() && Character.isHighSurrogate(value.charAt(end - 1))) end--;
            input.accept(Wire.json("kind", "text", "text", value.substring(start, end)));
        }
        return true;
    }

    private boolean deleteRemote(int before, int after) {
        if (!active()) return false;
        press(BACKSPACE, Math.min(before, 64));
        press(DELETE, Math.min(after, 64));
        return true;
    }

    private boolean press(int key, int count) {
        if (!active()) return false;
        while (count > 0) {
            var events = new JSONArray();
            for (int i = 0; i < 8 && count > 0; i++, count--) {
                events.put(Wire.json("kind", "keyDown", "virtualKey", key));
                events.put(Wire.json("kind", "keyUp", "virtualKey", key));
            }
            input.accept(Wire.json("kind", "batch", "events", events));
        }
        return true;
    }

    private boolean active() { return isFocused() && isShown(); }
}
