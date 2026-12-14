package com.patrice.remotedebugger;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.GestureDescription;
import android.graphics.Path;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.view.KeyEvent;
import android.view.accessibility.AccessibilityEvent;

import org.json.JSONObject;

import java.util.ArrayDeque;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
import java.util.function.Supplier;

public final class PhoneTouch extends AccessibilityService {
    private static volatile PhoneTouch service;

    @Override protected void onServiceConnected() { service = this; }
    @Override public void onAccessibilityEvent(AccessibilityEvent ignored) {}
    @Override public void onInterrupt() {}
    @Override public void onDestroy() { if (service == this) service = null; super.onDestroy(); }

    static boolean ready() { return service != null; }

    static boolean canLockScreen() {
        var device = service;
        try {
            return device != null && device.getSystemActions().stream().anyMatch(action -> action.getId() == GLOBAL_ACTION_LOCK_SCREEN);
        } catch (RuntimeException unavailable) { return false; }
    }

    static boolean lockScreen() {
        var device = service;
        try { return device != null && device.performGlobalAction(GLOBAL_ACTION_LOCK_SCREEN); }
        catch (RuntimeException unavailable) { return false; }
    }

    static final class Input {
        private record Touch(GestureDescription gesture, BooleanSupplier allowed) {}
        private final Handler main = new Handler(Looper.getMainLooper());
        private final ArrayDeque<Touch> gestures = new ArrayDeque<>();
        private boolean dispatching;
        private Path stroke;
        private long pressed;
        private int downX, downY, points;
        private String downLayout = "";
        private boolean moved;

        boolean apply(JSONObject request, Supplier<PhoneCapture.Geometry> layout, BooleanSupplier allowed) throws Exception {
            var result = new CompletableFuture<Boolean>();
            main.post(() -> {
                try { result.complete(allowed.getAsBoolean() && applyOnPhone(request, layout.get(), allowed)); }
                catch (RuntimeException error) { result.completeExceptionally(error); }
            });
            return result.get(4, TimeUnit.SECONDS);
        }

        private boolean applyOnPhone(JSONObject request, PhoneCapture.Geometry layout, BooleanSupplier allowed) {
            var device = service;
            String kind = request.optString("kind");
            if ("release".equals(kind)) { stroke = null; gestures.clear(); return true; }
            if ("keepAlive".equals(kind) || "pointer".equals(kind) || "pointerLeave".equals(kind)) return true;
            if (device == null) return false;
            if ("system".equals(kind)) {
                int button = PhoneGestures.systemAction(request.optString("action"));
                return button != 0 && device.performGlobalAction(button);
            }
            if ("touch".equals(kind)) {
                var command = PhoneGestures.read(request, layout);
                if (command == null) return false;
                if (command.system() != 0 && device.performGlobalAction(command.system())) return true;
                return enqueue(command.touch(), allowed);
            }
            if ("batch".equals(kind)) {
                var events = request.optJSONArray("events");
                if (events == null || events.length() < 1 || events.length() > 16) return false;
                for (int i = 0; i < events.length(); i++) {
                    var item = events.optJSONObject(i);
                    if (item == null || "batch".equals(item.optString("kind")) || !allowed.getAsBoolean() || !applyOnPhone(item, layout, allowed)) return false;
                }
                return true;
            }
            if ("text".equals(kind) || "keyDown".equals(kind) || "keyUp".equals(kind)) return keyboard(device, request, kind);
            if (layout == null || !layout.id().equals(request.optString("layoutId"))) { stroke = null; return false; }
            int x = request.optInt("x", -1), y = request.optInt("y", -1);
            if (!layout.contains(x, y)) return false;
            return switch (kind) {
                case "down" -> {
                    stroke = new Path(); stroke.moveTo(x, y);
                    downX = x; downY = y; moved = false; points = 1; downLayout = layout.id(); pressed = SystemClock.uptimeMillis();
                    yield true;
                }
                case "move" -> { if (stroke != null && downLayout.equals(layout.id())) addPoint(x, y); yield true; }
                case "up" -> {
                    if (stroke == null || !downLayout.equals(layout.id())) { stroke = null; yield true; }
                    addPoint(x, y);
                    Path path = stroke; stroke = null;
                    long elapsed = SystemClock.uptimeMillis() - pressed;
                    boolean held = "right".equals(request.optString("button")) || elapsed >= 450;
                    yield gesture(path, moved ? Math.max(80, Math.min(450, elapsed)) : held ? 600 : 45, allowed);
                }
                case "wheel" -> {
                    int delta = request.optInt("delta");
                    Path path = new Path(); path.moveTo(x, y);
                    int target = Math.max(0, Math.min(layout.height() - 1, y + Integer.signum(delta) * layout.height() / 4));
                    path.lineTo(x, target);
                    yield delta == 0 || gesture(path, 180, allowed);
                }
                default -> false;
            };
        }

        private void addPoint(int x, int y) {
            moved |= Math.abs(x - downX) > 8 || Math.abs(y - downY) > 8;
            if (points++ < 128) stroke.lineTo(x, y);
        }

        private boolean gesture(Path path, long duration, BooleanSupplier allowed) {
            var description = new GestureDescription.Builder()
                    .addStroke(new GestureDescription.StrokeDescription(path, 0, duration)).build();
            return enqueue(description, allowed);
        }

        private boolean enqueue(GestureDescription description, BooleanSupplier allowed) {
            if (gestures.size() >= 12) return false;
            gestures.addLast(new Touch(description, allowed));
            dispatchNext();
            return true;
        }

        private void dispatchNext() {
            if (dispatching) return;
            var device = service;
            while (device != null && !gestures.isEmpty()) {
                var touch = gestures.removeFirst();
                if (!touch.allowed().getAsBoolean()) continue;
                dispatching = device.dispatchGesture(touch.gesture(), new GestureResultCallback() {
                    @Override public void onCompleted(GestureDescription ignored) { completed(); }
                    @Override public void onCancelled(GestureDescription ignored) { completed(); }
                    private void completed() { dispatching = false; dispatchNext(); }
                }, main);
                if (dispatching) return;
            }
            gestures.clear();
        }

        private static boolean keyboard(PhoneTouch device, JSONObject request, String kind) {
            int key = request.optInt("virtualKey");
            if (key == 27) return "keyUp".equals(kind) || device.performGlobalAction(GLOBAL_ACTION_BACK);
            var ime = device.getInputMethod();
            var editor = ime == null ? null : ime.getCurrentInputConnection();
            if (editor == null) return false;
            if ("text".equals(kind)) {
                String text = request.optString("text");
                if (text.length() > 8192) return false;
                editor.commitText(text, 1, null);
                return true;
            }
            int android = switch (key) {
                case 8 -> KeyEvent.KEYCODE_DEL;
                case 9 -> KeyEvent.KEYCODE_TAB;
                case 13 -> KeyEvent.KEYCODE_ENTER;
                case 32 -> KeyEvent.KEYCODE_SPACE;
                case 35 -> KeyEvent.KEYCODE_MOVE_END;
                case 36 -> KeyEvent.KEYCODE_MOVE_HOME;
                case 37 -> KeyEvent.KEYCODE_DPAD_LEFT;
                case 38 -> KeyEvent.KEYCODE_DPAD_UP;
                case 39 -> KeyEvent.KEYCODE_DPAD_RIGHT;
                case 40 -> KeyEvent.KEYCODE_DPAD_DOWN;
                case 46 -> KeyEvent.KEYCODE_FORWARD_DEL;
                default -> KeyEvent.KEYCODE_UNKNOWN;
            };
            if (android == KeyEvent.KEYCODE_UNKNOWN) return false;
            editor.sendKeyEvent(new KeyEvent("keyDown".equals(kind) ? KeyEvent.ACTION_DOWN : KeyEvent.ACTION_UP, android));
            return true;
        }
    }
}
