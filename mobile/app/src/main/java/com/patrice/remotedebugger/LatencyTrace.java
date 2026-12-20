package com.patrice.remotedebugger;

import android.util.Log;

/** Opt-in local timings only. Correlation IDs never contain pixels, coordinates or input content. */
final class LatencyTrace {
    private static final String TAG = "RDLatency";
    static volatile boolean enabled;

    static void refresh() { enabled = Log.isLoggable(TAG, Log.VERBOSE); }

    static void mark(String phase, long id, long source) {
        if (enabled) Log.d(TAG, phase + "," + id + "," + System.currentTimeMillis() + "," + source);
    }
}
