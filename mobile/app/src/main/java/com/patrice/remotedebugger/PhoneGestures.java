package com.patrice.remotedebugger;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.GestureDescription;
import android.graphics.Path;

import org.json.JSONObject;

final class PhoneGestures {
    static final int MAX_STROKES = 10, MAX_POINTS = 128;

    static int systemAction(String action) {
        return switch (action) {
            case "back" -> AccessibilityService.GLOBAL_ACTION_BACK;
            case "home" -> AccessibilityService.GLOBAL_ACTION_HOME;
            case "overview" -> AccessibilityService.GLOBAL_ACTION_RECENTS;
            case "notifications" -> AccessibilityService.GLOBAL_ACTION_NOTIFICATIONS;
            case "quick_settings" -> AccessibilityService.GLOBAL_ACTION_QUICK_SETTINGS;
            default -> 0;
        };
    }

    static int edgeAction(int x, int y, int endX, int endY, int width, int height, long duration, int fingers) {
        int dx = endX - x, dy = endY - y;
        int edgeX = Math.max(12, width / 28), edgeY = Math.max(12, height / 35);
        if (y <= edgeY && dy > height / 11 && dy > Math.abs(dx))
            return systemAction(fingers > 1 ? "quick_settings" : "notifications");
        if (fingers != 1) return 0;
        if (y >= height - edgeY && -dy > height / 12 && -dy > Math.abs(dx))
            return systemAction(duration >= 400 ? "overview" : "home");
        if (Math.abs(dx) > Math.abs(dy) && (x <= edgeX && dx > width / 12 || x >= width - edgeX && -dx > width / 12))
            return systemAction("back");
        return 0;
    }

    record Command(GestureDescription touch, int system) {}

    static Command read(JSONObject value, PhoneCapture.Geometry display) {
        if (display == null || !display.id().equals(value.optString("layoutId"))) return null;
        var strokes = value.optJSONArray("strokes");
        if (strokes == null || strokes.length() < 1 || strokes.length() > MAX_STROKES) return null;
        var result = new GestureDescription.Builder();
        int system = 0;
        for (int i = 0; i < strokes.length(); i++) {
            var stroke = strokes.optJSONObject(i);
            if (stroke == null) return null;
            var points = stroke.optJSONArray("points");
            long start = stroke.optLong("start", -1), duration = stroke.optLong("duration", -1);
            if (points == null || points.length() < 1 || points.length() > MAX_POINTS || start < 0 || start > 1000 || duration < 1 || duration > 1000)
                return null;
            var path = new Path();
            int firstX = 0, firstY = 0, lastX = 0, lastY = 0;
            for (int point = 0; point < points.length(); point++) {
                var location = points.optJSONArray(point);
                if (location == null || location.length() != 2) return null;
                lastX = location.optInt(0, -1); lastY = location.optInt(1, -1);
                if (!display.contains(lastX, lastY)) return null;
                if (point == 0) { firstX = lastX; firstY = lastY; path.moveTo(lastX, lastY); }
                else path.lineTo(lastX, lastY);
            }
            if (i == 0) system = edgeAction(firstX, firstY, lastX, lastY, display.width(), display.height(), duration, strokes.length());
            result.addStroke(new GestureDescription.StrokeDescription(path, start, duration));
        }
        return new Command(result.build(), system);
    }
}
