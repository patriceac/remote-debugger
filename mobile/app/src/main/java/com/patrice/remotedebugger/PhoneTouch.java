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
import java.util.Objects;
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

    static final class Input implements AutoCloseable {
        private record Touch(GestureDescription gesture, Drag drag, BooleanSupplier allowed) {}
        private final Handler main = new Handler(Looper.getMainLooper());
        private final ArrayDeque<Touch> gestures = new ArrayDeque<>();
        private final Runnable checkHeld = this::dispatchNext;
        private final GestureResultCallback completion = new GestureResultCallback() {
            @Override public void onCompleted(GestureDescription ignored) { dispatching = false; dispatchNext(); }
            @Override public void onCancelled(GestureDescription ignored) { clear(); }
        };
        private boolean dispatching;
        private volatile boolean closed;
        private Drag pressed;

        boolean apply(JSONObject request, Supplier<PhoneCapture.Geometry> layout, BooleanSupplier allowed) throws Exception {
            var result = new CompletableFuture<Boolean>();
            main.post(() -> {
                try {
                    var display = layout.get();
                    result.complete(!closed && allowed.getAsBoolean() && applyOnPhone(request, display,
                            () -> !closed && allowed.getAsBoolean() && Objects.equals(display, layout.get())));
                } catch (RuntimeException error) { result.completeExceptionally(error); }
            });
            return result.get(4, TimeUnit.SECONDS);
        }

        @Override public void close() {
            closed = true;
            main.post(this::release);
        }

        boolean applyOnPhone(JSONObject request, PhoneCapture.Geometry layout, BooleanSupplier allowed) {
            var device = service;
            String kind = request.optString("kind");
            if ("release".equals(kind)) { release(); return true; }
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
                return enqueue(new Touch(command.touch(), null, allowed));
            }
            if ("batch".equals(kind)) {
                var events = request.optJSONArray("events");
                if (events == null || events.length() < 1 || events.length() > 16) return false;
                boolean applied = true;
                for (int i = 0; i < events.length(); i++) {
                    var item = events.optJSONObject(i);
                    if (item == null || "batch".equals(item.optString("kind")) || !allowed.getAsBoolean()) {
                        release();
                        return false;
                    }
                    // A rejected key must not swallow a later finger-up in the same batch.
                    if (!applyOnPhone(item, layout, allowed)) {
                        LatencyTrace.mark("batchRejected", i, events.length());
                        applied = false;
                    }
                }
                return applied;
            }
            if ("text".equals(kind) || "keyDown".equals(kind) || "keyUp".equals(kind)) return keyboard(device, request, kind);
            if (layout == null || !layout.id().equals(request.optString("layoutId"))) { release(); return false; }
            int x = request.optInt("x", -1), y = request.optInt("y", -1);
            if (!layout.contains(x, y)) { release(); return false; }
            return switch (kind) {
                case "down" -> {
                    if (pressed != null) release();
                    yield enqueue(new Touch(null, new Drag(x, y), allowed));
                }
                case "move", "up" -> {
                    if (pressed == null) yield true;
                    pressed.move(x, y);
                    if ("up".equals(kind)) {
                        pressed.finish("right".equals(request.optString("button")));
                        pressed = null;
                    }
                    dispatchNext();
                    yield true;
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

        // One queue entry per press. While Android runs a segment, replace only its pending endpoint.
        private static final class Drag {
            private final int downX, downY;
            private final long downAt = SystemClock.uptimeMillis();
            private int x, y, sentX, sentY;
            private long started, hold;
            private boolean moved, ending;
            private GestureDescription.StrokeDescription stroke;

            Drag(int x, int y) {
                downX = sentX = this.x = x;
                downY = sentY = this.y = y;
            }

            void move(int x, int y) {
                this.x = x;
                this.y = y;
                moved |= Math.abs(x - downX) > 8 || Math.abs(y - downY) > 8;
            }

            void finish(boolean right) {
                ending = true;
                // Even a down/up pair in one batch should register for about one display frame.
                if (!moved) hold = right || SystemClock.uptimeMillis() - downAt >= 450 ? 600 : 16;
            }

            void release() {
                x = sentX;
                y = sentY;
                hold = 0;
                ending = true;
            }

            GestureDescription next() {
                boolean moving = x != sentX || y != sentY;
                if (stroke != null && !moving && !ending) return null;
                long now = SystemClock.uptimeMillis();
                if (stroke == null) started = now;
                long duration = Math.max(moving ? 24 : 1, hold - (now - started));
                var path = new Path();
                path.moveTo(sentX, sentY);
                path.lineTo(x, y);
                stroke = stroke == null ? new GestureDescription.StrokeDescription(path, 0, duration, !ending)
                        : stroke.continueStroke(path, 0, duration, !ending);
                sentX = x;
                sentY = y;
                return new GestureDescription.Builder().addStroke(stroke).build();
            }
        }

        private void release() {
            pressed = null;
            var active = gestures.peekFirst();
            gestures.clear();
            // Only lift the finger already on screen. Never dispatch a queued move after release.
            if (active != null && active.drag != null && active.drag.stroke != null) {
                active.drag.release();
                gestures.add(active);
            }
            dispatchNext();
        }

        private boolean gesture(Path path, long duration, BooleanSupplier allowed) {
            var description = new GestureDescription.Builder()
                    .addStroke(new GestureDescription.StrokeDescription(path, 0, duration)).build();
            return enqueue(new Touch(description, null, allowed));
        }

        private boolean enqueue(Touch touch) {
            if (gestures.size() >= 12) return false;
            if (touch.drag != null) pressed = touch.drag;
            gestures.addLast(touch);
            dispatchNext();
            return dispatching || !gestures.isEmpty();
        }

        private void clear() {
            dispatching = false;
            gestures.clear();
            pressed = null;
        }

        private void dispatchNext() {
            if (dispatching) return;
            main.removeCallbacks(checkHeld);
            var device = service;
            while (device != null && !gestures.isEmpty()) {
                var touch = gestures.getFirst();
                var drag = touch.drag;
                if (closed || !touch.allowed.getAsBoolean()) {
                    if (pressed == drag) pressed = null;
                    if (drag == null || drag.stroke == null) { gestures.removeFirst(); continue; }
                    drag.release();
                }
                var gesture = drag == null ? touch.gesture : drag.next();
                if (gesture == null) {
                    // Rotation or revocation can occur during a stationary hold without another mouse event.
                    main.postDelayed(checkHeld, 100);
                    return;
                }
                if (drag == null || drag.ending) gestures.removeFirst();
                try { dispatching = device.dispatchGesture(gesture, completion, main); }
                catch (RuntimeException unavailable) { break; }
                if (dispatching) return;
                break;
            }
            clear();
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
