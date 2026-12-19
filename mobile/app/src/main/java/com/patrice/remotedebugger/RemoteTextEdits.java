package com.patrice.remotedebugger;

import android.icu.text.BreakIterator;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Consumer;

/** Translates changes to the IME's text and caret into ordered Windows input. */
final class RemoteTextEdits {
    private static final int LEFT = 37, RIGHT = 39, BACKSPACE = 8, DELETE = 46, ENTER = 13;
    private static final int MAX_BATCH = 16, MAX_TEXT = 8192;
    private final Consumer<JSONObject> input;
    private final BreakIterator characters = BreakIterator.getCharacterInstance();
    private final List<JSONObject> events = new ArrayList<>();
    private int caret;

    RemoteTextEdits(Consumer<JSONObject> input) { this.input = input; }

    static JSONObject pasteAfterWrite(Object reply) throws IOException {
        if (!Wire.object(reply).optBoolean("applied")) throw new UiError.Io(R.string.operation_failed);
        return shortcut(17, 86); // Ctrl+V
    }

    static JSONObject shortcut(int... keys) {
        var batch = new JSONArray();
        for (int key : keys) batch.put(Wire.json("kind", "keyDown", "virtualKey", key));
        for (int i = keys.length - 1; i >= 0; i--) batch.put(Wire.json("kind", "keyUp", "virtualKey", keys[i]));
        return Wire.json("kind", "batch", "events", batch);
    }

    void reset(int position) {
        caret = position;
        events.clear();
    }

    void replace(String before, int start, int removed, String inserted) {
        String old = before.substring(start, start + removed);
        if (old.equals(inserted)) return;
        if (inserted.isEmpty() && start == caret) {
            for (int i = steps(old, 0, removed); i > 0; i--) press(DELETE);
            return;
        }
        int common = 0;
        while (common < Math.min(old.length(), inserted.length()) && old.charAt(common) == inserted.charAt(common)) common++;
        // A shared prefix can end inside a surrogate pair or a composed character.
        common = boundaryBefore(inserted, boundaryBefore(old, common));
        move(before, start + removed);
        for (int i = steps(old, common, removed); i > 0; i--) press(BACKSPACE);
        type(inserted.substring(common));
        caret = start + inserted.length();
    }

    void move(CharSequence text, int position) {
        int key = position < caret ? LEFT : RIGHT;
        for (int i = steps(text, Math.min(caret, position), Math.max(caret, position)); i > 0; i--) press(key);
        caret = position;
    }

    int step(CharSequence text, int position, boolean left) {
        characters.setText(text.toString());
        return left ? characters.preceding(position) : characters.following(position);
    }

    void press(int key) {
        events.add(Wire.json("kind", "keyDown", "virtualKey", key));
        events.add(Wire.json("kind", "keyUp", "virtualKey", key));
    }

    void flush() {
        for (int start = 0, end; start < events.size(); start = end) {
            end = Math.min(start + MAX_BATCH, events.size());
            if ("keyDown".equals(events.get(end - 1).optString("kind"))) end--;
            var group = events.subList(start, end);
            input.accept(group.size() == 1 ? group.get(0) : Wire.json("kind", "batch", "events", new JSONArray(group)));
        }
        events.clear();
    }

    private int steps(CharSequence text, int from, int to) {
        if (from == to) return 0;
        characters.setText(text.subSequence(from, to).toString());
        int count = 0;
        while (characters.next() != BreakIterator.DONE) count++;
        return count;
    }

    private int boundaryBefore(String text, int position) {
        if (position == 0 || position == text.length()) return position;
        characters.setText(text);
        return characters.isBoundary(position) ? position : characters.preceding(position);
    }

    private void type(String text) {
        int start = 0;
        for (int i = 0; i < text.length(); i++) {
            char character = text.charAt(i);
            if (character != '\r' && character != '\n') continue;
            addText(text, start, i);
            press(ENTER);
            if (character == '\r' && i + 1 < text.length() && text.charAt(i + 1) == '\n') i++;
            start = i + 1;
        }
        addText(text, start, text.length());
    }

    private void addText(String text, int start, int limit) {
        while (start < limit) {
            int end = Math.min(start + MAX_TEXT, limit);
            if (end < limit && Character.isHighSurrogate(text.charAt(end - 1))) end--;
            events.add(Wire.json("kind", "text", "text", text.substring(start, end)));
            start = end;
        }
    }
}
