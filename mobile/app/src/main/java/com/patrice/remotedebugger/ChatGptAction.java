package com.patrice.remotedebugger;

import android.util.JsonReader;
import android.util.JsonToken;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.io.StringReader;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/** Approval coordinates are in the exact screenshot sent to the model. Only input uses remote pixels. */
record ChatGptAction(String kind, JSONObject input, String text, int x, int y, int endX, int endY, boolean sensitive) {
    private static final List<String> WINDOWS = List.of("click", "double_click", "right_click", "scroll_up", "scroll_down", "key", "type", "wait");
    private static final List<String> ANDROID = List.of("tap", "long_press", "swipe", "back", "home", "overview", "type", "wait");
    private static final Map<String, Integer> KEYS = Map.of("Enter", 13, "Tab", 9, "Escape", 27, "Backspace", 8,
            "ArrowLeft", 37, "ArrowUp", 38, "ArrowRight", 39, "ArrowDown", 40);

    private static List<String> kinds(boolean phone, boolean control) {
        return !control ? List.of("wait") : phone ? ANDROID : WINDOWS;
    }

    static JSONObject tool(boolean phone, boolean control) {
        var kind = Wire.json("type", "string", "enum", new JSONArray(kinds(phone, control)));
        var sensitive = Wire.json("type", "boolean", "description", "True if this step sends, posts, shares private data, "
                + "makes a purchase or payment, deletes data, installs software, or changes accounts, permissions or security. "
                + "False for ordinary taps, swipes, navigation, searches, draft text and keys that do not commit such an action.");
        var fields = Wire.json("kind", kind, "sensitive", sensitive);
        String description = "Use wait to briefly wait for a fresh screenshot.";
        if (control) {
            var pixel = Wire.json("type", new JSONArray().put("integer").put("null"), "minimum", 0);
            var text = Wire.json("type", new JSONArray().put("string").put("null"), "description",
                    "For type, literal single-line text up to 512 characters." + (phone ? "" : " For key, one of " + KEYS.keySet() + "."));
            fields = phone ? Wire.json("kind", kind, "sensitive", sensitive, "x", pixel, "y", pixel, "end_x", pixel, "end_y", pixel, "text", text)
                    : Wire.json("kind", kind, "sensitive", sensitive, "x", pixel, "y", pixel, "text", text);
            description += " Request one action. Use x,y in pixels of the latest screenshot, origin top left, starting at 0."
                    + (phone ? " For swipe supply end_x,end_y and start away from system edges." : "")
                    + " Set unused fields to null.";
        }
        return Wire.json("type", "function", "name", "remote_action", "strict", true, "description", description,
                "parameters", Wire.json("type", "object", "properties", fields, "required", fields.names(), "additionalProperties", false));
    }

    static ChatGptAction parse(String arguments, boolean phone, boolean control, SupportClient.Geometry g,
                               int imageWidth, int imageHeight) throws IOException {
        if (g == null || g.layout() == null || g.layout().isEmpty() || imageWidth <= 0 || imageHeight <= 0 ||
                g.width() <= 0 || g.height() <= 0 || (long) g.x() + g.width() - 1 > Integer.MAX_VALUE ||
                (long) g.y() + g.height() - 1 > Integer.MAX_VALUE) throw invalid();
        var args = read(arguments);
        if (!(args.remove("kind") instanceof String kind) || !kinds(phone, control).contains(kind) ||
                !(args.remove("sensitive") instanceof Boolean sensitive)) throw invalid();
        int x = -1, y = -1, endX = -1, endY = -1;
        String text = "";
        JSONObject input;
        switch (kind) {
            case "wait" -> input = null;
            case "back", "home", "overview" -> input = Wire.json("kind", "system", "action", kind);
            case "type", "key" -> {
                if (!(args.remove("text") instanceof String value) || value.isEmpty() || value.length() > 512 ||
                        value.codePoints().anyMatch(c -> Character.isISOControl(c) || Character.getType(c) == Character.FORMAT ||
                                Character.getType(c) == Character.SURROGATE || c == 0x2028 || c == 0x2029)) throw invalid();
                text = value;
                if (kind.equals("key")) {
                    if (!KEYS.containsKey(text)) throw invalid();
                    input = RemoteTextEdits.shortcut(KEYS.get(text));
                } else {
                    input = Wire.json("kind", "text", "text", text);
                    if (!phone) input = batch(new JSONArray().put(input));
                }
            }
            default -> {
                x = coordinate(args, "x", imageWidth);
                y = coordinate(args, "y", imageHeight);
                int px = g.x() + scale(x, g.width(), imageWidth), py = g.y() + scale(y, g.height(), imageHeight);
                if (phone) {
                    var points = new JSONArray().put(new JSONArray().put(px).put(py));
                    int duration = kind.equals("long_press") ? 600 : 60;
                    if (kind.equals("swipe")) {
                        endX = coordinate(args, "end_x", imageWidth);
                        endY = coordinate(args, "end_y", imageHeight);
                        int ex = g.x() + scale(endX, g.width(), imageWidth), ey = g.y() + scale(endY, g.height(), imageHeight);
                        duration = 320;
                        // The phone translates edge swipes into system commands. Require an explicit action instead.
                        if (px == ex && py == ey || PhoneGestures.edgeAction(px, py, ex, ey, g.width(), g.height(), duration, 1) != 0)
                            throw invalid();
                        points.put(new JSONArray().put(ex).put(ey));
                    }
                    var stroke = Wire.json("start", 0, "duration", duration, "points", points);
                    input = Wire.json("kind", "touch", "layoutId", g.layout(), "strokes", new JSONArray().put(stroke));
                } else input = mouse(kind, g.layout(), px, py);
            }
        }
        if (!args.isEmpty()) throw invalid();
        return new ChatGptAction(kind, input, text, x, y, endX, endY, sensitive);
    }

    private static int scale(int pixel, int size, int imageSize) { return (int) ((long) pixel * size / imageSize); }

    private static int coordinate(Map<String, Object> args, String name, int size) throws IOException {
        if (!(args.remove(name) instanceof Integer value) || value < 0 || value >= size) throw invalid();
        return value;
    }

    private static JSONObject mouse(String kind, String layout, int x, int y) {
        var events = new JSONArray();
        if (kind.startsWith("scroll_")) {
            events.put(Wire.json("kind", "wheel", "x", x, "y", y, "layoutId", layout, "delta", kind.equals("scroll_up") ? 360 : -360));
        } else {
            String button = kind.equals("right_click") ? "right" : "left";
            for (int i = kind.equals("double_click") ? 2 : 1; i > 0; i--) {
                events.put(Wire.json("kind", "down", "x", x, "y", y, "layoutId", layout, "button", button));
                events.put(Wire.json("kind", "up", "x", x, "y", y, "layoutId", layout, "button", button));
            }
        }
        return batch(events);
    }

    // On Windows a batch always returns an explicit "applied" acknowledgement, including for text and scrolling.
    private static JSONObject batch(JSONArray events) { return Wire.json("kind", "batch", "events", events); }

    private static Map<String, Object> read(String arguments) throws IOException {
        if (arguments == null || arguments.length() > 4096) throw invalid();
        var values = new HashMap<String, Object>();
        try (var reader = new JsonReader(new StringReader(arguments))) {
            reader.beginObject();
            while (reader.hasNext()) {
                String name = reader.nextName();
                if (values.containsKey(name) || !List.of("kind", "sensitive", "x", "y", "end_x", "end_y", "text").contains(name)) throw invalid();
                values.put(name, switch (reader.peek()) {
                    case STRING -> reader.nextString();
                    case NUMBER -> Integer.valueOf(reader.nextString());
                    case BOOLEAN -> reader.nextBoolean();
                    case NULL -> { reader.nextNull(); yield null; }
                    default -> throw invalid();
                });
            }
            reader.endObject();
            if (reader.peek() != JsonToken.END_DOCUMENT) throw invalid();
        } catch (IOException | IllegalStateException | NumberFormatException badInput) { throw invalid(); }
        values.values().removeIf(Objects::isNull);
        return values;
    }

    private static IOException invalid() { return new IOException("Invalid remote action."); }
}
