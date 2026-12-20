package com.patrice.remotedebugger;

import org.json.JSONObject;

import java.io.DataInputStream;
import java.io.IOException;
import java.util.ArrayDeque;
import java.util.concurrent.TimeUnit;

/** One controller stream. The encoder never waits on the network. */
final class PhoneStream implements AutoCloseable {
    record Profile(boolean avc, ConnectionRoute route, int fps, int edge, int quality, int bitrate) {
        static Profile requested(JSONObject args, ConnectionRoute route) {
            boolean relay = route == ConnectionRoute.RELAY;
            int requested = Math.max(1, args.optInt("fps", 30));
            // Older controllers express their relay preference through the 3 fps request.
            boolean low = relay && args.optBoolean("relayEconomy", requested <= 3);
            return new Profile("auto".equals(args.optString("codec")) && args.optBoolean("h264"), route,
                    Math.min(requested, low ? 3 : 30),
                    Math.max(320, Math.min(args.optInt("maxWidth", 1440), low ? 1280 : 1440)),
                    Math.max(20, Math.min(args.optInt("quality", 76), low ? 55 : 90)),
                    low ? 280_000 : relay ? 2_000_000 : route == ConnectionRoute.WAN ? 2_400_000 : 4_000_000);
        }

        Profile limit(Profile other) {
            var shared = route == ConnectionRoute.RELAY || other.route == ConnectionRoute.RELAY ? ConnectionRoute.RELAY
                    : route == ConnectionRoute.WAN || other.route == ConnectionRoute.WAN ? ConnectionRoute.WAN : ConnectionRoute.LAN;
            return new Profile(avc && other.avc, shared, Math.min(fps, other.fps), Math.min(edge, other.edge),
                    Math.min(quality, other.quality), Math.min(bitrate, other.bitrate));
        }
    }

    record Frame(PhoneCapture.Geometry geometry, int width, int height, long captured, byte[] data,
                 boolean avc, boolean key) {
        String codec() { return avc ? "h264" : "jpeg"; }
    }
    private record Sent(long sequence, long time) {}

    final Profile profile;
    private final ArrayDeque<Frame> ready = new ArrayDeque<>();
    private final ArrayDeque<Sent> outstanding = new ArrayDeque<>();
    private boolean needKey = true, congested, closed;
    private IOException failure;
    private long nextReview, nextSend;
    private volatile int pressure;
    private volatile boolean slowWan;

    PhoneStream(Profile profile) { this.profile = profile; }

    Profile captureProfile() {
        if (!slowWan) return profile;
        return new Profile(true, ConnectionRoute.WAN, Math.min(15, profile.fps()), Math.min(960, profile.edge()),
                profile.quality(), 360_000);
    }

    int bitrate() {
        if (slowWan) return pressure == 3 ? 180_000 : 360_000;
        return profile.bitrate() * (100 - 22 * pressure) / 100;
    }
    int quality() { return Math.max(20, profile.quality() - 9 * pressure); }
    int jpegFps() { return Math.max(1, profile.fps() / (1 + pressure)); }

    // Drop old JPEGs immediately. After dropping an AVC reference, resume only at a new IDR.
    synchronized boolean offer(Frame frame) {
        if (closed) return false;
        if (frame.key() || !frame.avc()) {
            if (!ready.isEmpty() && !frame.avc()) congested = true;
            ready.clear();
            needKey = !frame.avc();
        } else if (needKey) return false;
        else if (ready.size() >= 3) {
            ready.clear();
            congested = needKey = true;
            return true;
        }
        ready.addLast(frame);
        notifyAll();
        return false;
    }

    synchronized void reset() { ready.clear(); needKey = true; }

    synchronized Frame next(int timeoutMs) throws InterruptedException, IOException {
        long end = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMs);
        while (!closed) {
            if (failure != null) throw failure;
            long now = System.nanoTime();
            if (!outstanding.isEmpty() && now - outstanding.getFirst().time() > TimeUnit.SECONDS.toNanos(12))
                throw new IOException("Phone screen acknowledgement timed out.");
            long remaining = end - now;
            if (!ready.isEmpty() && outstanding.size() < (slowWan ? 1 : 3)) {
                if (now >= nextSend) {
                    var frame = ready.removeFirst();
                    long interval = TimeUnit.SECONDS.toNanos(1) / profile.fps();
                    // Hardware AVC is already paced. Let a direct stream catch up by one frame
                    // after encoder or ACK jitter, without exceeding the sustained frame rate.
                    nextSend = frame.avc() && profile.route() != ConnectionRoute.RELAY ? Math.max(now, nextSend + interval) : now + interval;
                    return frame;
                }
                remaining = Math.min(remaining, nextSend - now);
            }
            if (remaining <= 0) return null;
            TimeUnit.NANOSECONDS.timedWait(this, remaining);
        }
        return null;
    }

    synchronized void sending(long sequence) {
        outstanding.addLast(new Sent(sequence, System.nanoTime()));
    }

    void readAcks(DataInputStream input) {
        try {
            while (true) {
                // Keep reading when idle so an old viewer cannot keep the capture profile alive after disconnect.
                synchronized (this) { if (closed) return; }
                acknowledge(Wire.object(Wire.read(input)).optLong("sequence", Long.MIN_VALUE), System.nanoTime());
            }
        } catch (IOException e) {
            synchronized (this) { failure = e; notifyAll(); }
        }
    }

    synchronized void acknowledge(long sequence, long now) throws IOException {
        var sent = outstanding.pollFirst();
        if (sent == null || sent.sequence() != sequence)
            throw new IOException("The controller acknowledged a different screen frame.");
        if (now >= nextReview && sequence >= 0) {
            long latency = TimeUnit.NANOSECONDS.toMillis(now - sent.time());
            if (congested || latency > Math.max(120, 2500 / profile.fps())) pressure = Math.min(3, pressure + 1);
            else if (latency < Math.max(85, 1800 / profile.fps())) pressure = Math.max(0, pressure - 1);
            // Don't queue more pictures behind a slow cellular upload. Require recovery
            // across multiple reviews before restoring the original capture size.
            if (profile.avc() && profile.route() == ConnectionRoute.WAN) {
                if (pressure >= 2 && (congested || latency >= 200)) slowWan = true;
                else if (pressure == 0) slowWan = false;
            }
            congested = false;
            nextReview = now + TimeUnit.SECONDS.toNanos(1);
        }
        notifyAll();
    }

    @Override public synchronized void close() {
        closed = true;
        ready.clear();
        notifyAll();
    }
}
