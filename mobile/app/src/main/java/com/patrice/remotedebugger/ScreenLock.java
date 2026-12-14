package com.patrice.remotedebugger;

import android.content.SharedPreferences;

import org.json.JSONObject;

import java.util.Locale;

final class ScreenLock {
    private final SharedPreferences preferences;
    private final String key;

    ScreenLock(SharedPreferences preferences, String fingerprint) {
        this.preferences = preferences;
        key = "lock-on-disconnect-" + fingerprint.toUpperCase(Locale.ROOT);
    }

    boolean enabled() { return preferences.getBoolean(key, false); }

    void setEnabled(boolean enabled) {
        preferences.edit().putBoolean(key, enabled).apply();
    }

    interface Request { Object call(String operation, JSONObject args) throws Exception; }

    static void send(Request request, String operation, boolean lock, boolean supported) throws Exception {
        // Older receivers can silently ignore unknown disconnect arguments.
        if (lock && !supported && !Wire.object(request.call("session.heartbeat", Wire.json())).optBoolean("canLockScreen"))
            throw new UiError.Io(R.string.lock_unavailable);
        var args = lock && !"screen.lock".equals(operation) ? Wire.json("lockScreen", true) : Wire.json();
        Object result = request.call(operation, args);
        if (lock && (!(result instanceof JSONObject reply) || !Boolean.TRUE.equals(reply.opt("lockRequested"))))
            throw new UiError.Io(R.string.lock_not_acknowledged);
    }
}
