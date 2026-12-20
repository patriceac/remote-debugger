package com.patrice.remotedebugger;

import org.json.JSONObject;

import java.io.DataInputStream;
import java.io.IOException;
import java.util.ArrayDeque;
import java.util.concurrent.TimeUnit;

/** One controller stream. The encoder never waits on the network. */
final class PhoneStream implements AutoCloseable {
    record Profile(boolean avc, ConnectionRoute route, int fps, int edge, int quality, int bitrate, boolean fastMotion) {
        static Profile requested(JSONObject args, ConnectionRoute route) {
            boolean relay = route == ConnectionRoute.RELAY;
            int requested = Math.max(1, args.optInt("fps", 30));
            // Older controllers express their relay preference through the 3 fps request.
            boolean low = relay && args.optBoolean("relayEconomy", requested <= 3);
            boolean avc = "auto".equals(args.optString("codec")) && args.optBoolean("h264");
            return new Profile(avc, route,
                    Math.min(requested, low ? 3 : 30),
                    Math.max(320, Math.min(args.optInt("maxWidth", 1440), low ? 1280 : 1440)),
                    Math.max(20, Math.min(args.optInt("quality", 76), low ? 55 : 90)),
                    low ? 280_000 : relay ? 2_000_000 : route == ConnectionRoute.WAN ? 2_400_000 : 4_000_000,
                    avc && route == ConnectionRoute.WAN && requested >= 30 && args.optInt("interactiveFps") >= 60);
        }

        Profile limit(Profile other) {
            var shared = route == ConnectionRoute.RELAY || other.route == ConnectionRoute.RELAY ? ConnectionRoute.RELAY
                    : route == ConnectionRoute.WAN || other.route == ConnectionRoute.WAN ? ConnectionRoute.WAN : ConnectionRoute.LAN;
            return new Profile(avc && other.avc, shared, Math.min(fps, other.fps), Math.min(edge, other.edge),
                    Math.min(quality, other.quality), Math.min(bitrate, other.bitrate), fastMotion && other.fastMotion);
        }

        Profile compact(boolean fast) {
            return new Profile(true, ConnectionRoute.WAN, fast ? 60 : fps, Math.min(720, edge), quality, 320_000, false);
        }
    }

    record Frame(PhoneCapture.Geometry geometry, int width, int height, long captured, byte[] data,
                 boolean avc, boolean key, long encodeUs) {
        String codec() { return avc ? "h264" : "jpeg"; }
    }
    private record Sent(long sequence, long time, int bytes) {}

    final Profile profile;
    private final ArrayDeque<Frame> ready = new ArrayDeque<>();
    private final ArrayDeque<Sent> outstanding = new ArrayDeque<>();
    private boolean needKey = true, congested, closed;
    private IOException failure;
    private long nextReview, nextSend;
    private volatile int pressure;
    private final boolean wanVideo;
    private volatile Profile moving;
    private int window, bytesInFlight;
    private long ackMs, lastVideo, priorityUntil;
    private volatile long compactUntil;

    PhoneStream(Profile profile) {
        this.profile = profile;
        wanVideo = profile.avc() && profile.route() == ConnectionRoute.WAN;
        window = wanVideo ? 2 : 3;
        moving = wanVideo ? profile.compact(profile.fastMotion()) : profile;
    }

    void disableFastMotion() { if (moving.fps() > 30) moving = profile.compact(false); }

    Profile captureProfile() { return captureProfile(System.nanoTime()); }
    Profile captureProfile(long now) { return now < compactUntil ? moving : profile; }

    // Keep a single smaller capture through a gesture or animation. A static screen's
    // occasional repeat frame must not prevent the return to full resolution.
    private void motion(long now) {
        if (pressure > 0 || ackMs >= 60 || now < compactUntil)
            compactUntil = now + TimeUnit.SECONDS.toNanos(4);
    }

    synchronized void interaction() {
        if (!wanVideo || closed) return;
        long now = System.nanoTime();
        priorityUntil = now + TimeUnit.MILLISECONDS.toNanos(350);
        motion(now);
        notifyAll();
    }

    int bitrate() {
        if (wanVideo && captureProfile() == moving) return pressure == 3 ? 180_000 : moving.bitrate();
        return profile.bitrate() * (100 - 22 * pressure) / 100;
    }
    int quality() { return Math.max(20, profile.quality() - 9 * pressure); }
    int jpegFps() { return Math.max(1, profile.fps() / (1 + pressure)); }

    // Drop old JPEGs immediately. After dropping an AVC reference, resume only at a new IDR.
    synchronized boolean offer(Frame frame) {
        if (closed) return false;
        if (wanVideo && frame.avc()) {
            long now = System.nanoTime();
            if (now < priorityUntil || lastVideo != 0 && now - lastVideo < TimeUnit.MILLISECONDS.toNanos(150))
                motion(now);
            lastVideo = now;
        }
        if (frame.key() || !frame.avc()) {
            if (!ready.isEmpty() && !frame.avc()) congested = true;
            ready.clear();
            needKey = !frame.avc();
        } else if (needKey) return false;
        // Keep at most one waiting WAN delta, plus its initial key if still pending.
        else if (wanVideo ? !ready.isEmpty() && (!ready.getFirst().key() || ready.size() >= 2) : ready.size() >= 3) {
            ready.clear();
            congested = needKey = true;
            return true;
        }
        ready.addLast(frame);
        notifyAll();
        return false;
    }

    synchronized void reset() { ready.clear(); needKey = true; lastVideo = 0; }

    synchronized Frame next(int timeoutMs) throws InterruptedException, IOException {
        long end = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMs);
        while (!closed) {
            if (failure != null) throw failure;
            long now = System.nanoTime();
            if (!outstanding.isEmpty() && now - outstanding.getFirst().time() > TimeUnit.SECONDS.toNanos(12))
                throw new IOException("Phone screen acknowledgement timed out.");
            long remaining = end - now;
            if (!ready.isEmpty() && canSend(ready.getFirst(), now)) {
                if (now >= nextSend || now < priorityUntil && ready.getFirst().avc()) {
                    var frame = ready.removeFirst();
                    long interval = TimeUnit.SECONDS.toNanos(1) / (frame.avc() ? captureProfile(now) : profile).fps();
                    // Hardware AVC is already paced. Let a direct stream catch up by one frame
                    // after encoder or ACK jitter, without exceeding the sustained frame rate.
                    nextSend = now < priorityUntil ? now : frame.avc() && profile.route() != ConnectionRoute.RELAY
                            ? Math.max(now, nextSend + interval) : now + interval;
                    return frame;
                }
                remaining = Math.min(remaining, nextSend - now);
            }
            if (remaining <= 0) return null;
            TimeUnit.NANOSECONDS.timedWait(this, remaining);
        }
        return null;
    }

    private boolean canSend(Frame frame, long now) {
        if (outstanding.size() < window) return true;
        // A small delta costs much less than the IDR we'd need after dropping it.
        // Use the age of the current burst. A previous stall can otherwise pin
        // the stream to one large key frame per round trip even after recovery.
        return wanVideo && frame.avc() && !frame.key() && ackMs > 0 &&
                now - outstanding.getFirst().time() < TimeUnit.MILLISECONDS.toNanos(160) &&
                outstanding.size() < (captureProfile(now).fps() > 30 ? 9 : 5) && bytesInFlight + frame.data().length <= 4096;
    }

    synchronized void sending(long sequence, int bytes) {
        bytesInFlight += bytes;
        outstanding.addLast(new Sent(sequence, System.nanoTime(), bytes));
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
        bytesInFlight -= sent.bytes();
        long latency = TimeUnit.NANOSECONDS.toMillis(now - sent.time());
        if (wanVideo && sequence >= 0) {
            ackMs = ackMs == 0 ? latency : (3 * ackMs + latency) / 4;
            // At 30 fps a 70-100 ms round trip needs three slots to avoid dropping
            // reference frames and repeatedly forcing a larger key frame.
            if (ackMs >= 180) window = 1;
            else if (ackMs <= 100 && profile.fps() > 20) window = 3;
            else if (ackMs <= 120 || window > 2) window = 2;
        }
        if (now >= nextReview && sequence >= 0) {
            if (congested || latency > Math.max(120, 2500 / profile.fps())) pressure = Math.min(3, pressure + 1);
            else if (latency < Math.max(85, 1800 / profile.fps())) pressure = Math.max(0, pressure - 1);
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
