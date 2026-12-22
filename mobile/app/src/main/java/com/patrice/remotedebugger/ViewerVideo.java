package com.patrice.remotedebugger;

/** Control heartbeats say nothing about the health of the separate screen stream. */
final class ViewerVideo {
    // Older WAN senders confirm idle screens every six seconds. New senders do so every two.
    static final long TIMEOUT_MS = 9000;
    private volatile long until;
    private boolean interrupted;

    void reset(boolean failed) { until = 0; interrupted = failed; }
    void frame(long now) { until = now + TIMEOUT_MS; interrupted = false; }
    void idle(long now) { if (live(now)) frame(now); }
    boolean live(long now) { return now < until; }
    long lastUpdate() { return until - TIMEOUT_MS; }
    long remaining(long now) { return until - now; }

    int status(int control, long now) {
        if (interrupted || until != 0 && !live(now)) return R.string.video_interrupted;
        return control == R.string.connected && until == 0 ? R.string.waiting_for_screen : control;
    }
}
