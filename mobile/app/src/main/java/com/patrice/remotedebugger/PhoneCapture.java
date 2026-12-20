package com.patrice.remotedebugger;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.Image;
import android.media.ImageReader;
import android.media.projection.MediaProjection;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.SystemClock;
import android.view.Surface;
import android.view.WindowManager;

import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.UUID;

final class PhoneCapture implements AutoCloseable {
    record Geometry(int width, int height, String id) {
        JSONObject json() { return Wire.json("x", 0, "y", 0, "width", width, "height", height, "layoutId", id); }
        boolean contains(int x, int y) { return x >= 0 && y >= 0 && x < width && y < height; }
    }
    private final MediaProjection projection;
    private final HandlerThread encoder = new HandlerThread("rd-phone-capture");
    private final Handler capture;
    private final int density;
    private final MediaProjection.Callback callback;
    private final Runnable stopped;
    private final ArrayList<PhoneStream> viewers = new ArrayList<>();
    private PhoneStream.Profile profile;
    private PhoneAvc avc;
    private int bitrate;
    private boolean avcFailed;
    private int generation;
    private VirtualDisplay display;
    private ImageReader reader;
    private Image pending;
    private final Runnable encodePending = this::encode;
    private volatile Geometry geometry;
    private PhoneStream.Frame jpeg;
    private Bitmap bitmap;
    private final ByteArrayOutputStream bytes = new ByteArrayOutputStream();
    private ByteBuffer packed;
    private volatile boolean closed;
    private long lastFrame;

    PhoneCapture(Context context, MediaProjection projection, Runnable stopped) {
        this.projection = projection;
        this.stopped = stopped;
        density = context.getResources().getDisplayMetrics().densityDpi;
        var bounds = context.getSystemService(WindowManager.class).getMaximumWindowMetrics().getBounds();
        encoder.start();
        capture = new Handler(encoder.getLooper());
        callback = new MediaProjection.Callback() {
            @Override public void onCapturedContentResize(int width, int height) {
                capture.post(() -> resize(width, height));
            }
            @Override public void onStop() { stopped.run(); }
        };
        projection.registerCallback(callback, new Handler(Looper.getMainLooper()));
        capture.post(() -> resize(bounds.width(), bounds.height()));
    }

    Geometry geometry() { return geometry; }

    void add(PhoneStream viewer) {
        capture.post(() -> {
            if (closed) return;
            viewers.add(viewer);
            configure();
            if (avc != null && viewers.size() > 1) avc.requestKeyFrame();
            else if (jpeg != null) viewer.offer(jpeg);
        });
    }

    void remove(PhoneStream viewer) {
        viewer.close();
        capture.post(() -> { if (!closed && viewers.remove(viewer)) configure(); });
    }

    void interaction() {
        capture.post(() -> {
            if (!closed && avc != null && viewers.size() == 1) viewers.get(0).interaction();
        });
    }

    void refresh() {
        capture.post(() -> {
            if (closed || display == null || profile == null) return;
            if (avc != null) avc.requestKeyFrame();
            else if (jpeg != null) publish(jpeg);
        });
    }

    private void resize(int width, int height) {
        if (closed || width <= 0 || height <= 0) return;
        if (geometry != null && geometry.width() == width && geometry.height() == height) return;
        geometry = new Geometry(width, height, UUID.randomUUID().toString());
        profile = null;
        configure();
    }

    // Keep a single projection display across rotation, reconnects and relay-to-direct handoff.
    private void configure() {
        PhoneStream.Profile next = null;
        for (var viewer : viewers) next = next == null ? viewer.captureProfile() : next.limit(viewer.captureProfile());
        if (geometry == null || java.util.Objects.equals(next, profile)) return;
        profile = next;
        try {
            detach();
            if (profile == null) return;
            var layout = geometry;
            double scale = Math.min(1, (double)profile.edge() / Math.max(layout.width(), layout.height()));
            int width = Math.max(1, (int)Math.round(layout.width() * scale));
            int height = Math.max(1, (int)Math.round(layout.height() * scale));
            if (profile.avc() && !avcFailed && width >= 16 && height >= 16) {
                try { startVideo(layout, width & ~15, height & ~15); return; }
                catch (Exception unsupported) { fallback(generation); return; }
            }
            reader = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 3);
            reader.setOnImageAvailableListener(this::queueJpeg, capture);
            attach(reader.getSurface(), width, height);
        } catch (RuntimeException error) { stopped.run(); }
    }

    private void attach(Surface surface, int width, int height) {
        if (display == null) {
            display = projection.createVirtualDisplay("Remote Debugger", width, height, density,
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, surface, null, capture);
            if (display == null) throw new IllegalStateException("The phone could not share its screen.");
        } else {
            display.resize(width, height, density);
            display.setSurface(surface);
        }
    }

    private void detach() {
        generation++;
        if (display != null) display.setSurface(null);
        capture.removeCallbacks(encodePending);
        if (pending != null) { pending.close(); pending = null; }
        if (reader != null) { reader.close(); reader = null; }
        if (avc != null) { avc.close(); avc = null; }
        if (bitmap != null) { bitmap.recycle(); bitmap = null; }
        packed = null;
        jpeg = null;
        lastFrame = 0;
        for (var viewer : viewers) viewer.reset();
    }

    private void startVideo(Geometry layout, int width, int height) throws Exception {
        int current = generation;
        bitrate = profile.bitrate();
        avc = new PhoneAvc(capture, width, height, profile, new PhoneAvc.Listener() {
            public void frame(byte[] data, boolean key, long encodeUs) {
                if (closed || generation != current) return;
                lastFrame = SystemClock.elapsedRealtimeNanos();
                publish(new PhoneStream.Frame(layout, width, height, System.currentTimeMillis(), data, true, key, encodeUs));
                if (viewers.size() == 1 && !profile.equals(viewers.get(0).captureProfile())) {
                    capture.post(() -> { if (!closed && generation == current) configure(); });
                    return;
                }
                int target = profile.bitrate();
                for (var viewer : viewers) target = Math.min(target, viewer.bitrate());
                if (target != bitrate && avc != null) avc.setBitrate(bitrate = target);
            }
            public void failed() { capture.post(() -> fallback(current)); }
        });
        attach(avc.surface(), width, height);
        capture.postDelayed(() -> { if (lastFrame == 0) fallback(current); }, 2000);
    }

    private void fallback(int current) {
        if (closed || current != generation) return;
        // A rejected high-rate mode falls back once for this viewer, even after an idle period.
        if (profile.fps() > 30) viewers.forEach(PhoneStream::disableFastMotion);
        else avcFailed = true;
        profile = null;
        configure();
    }

    private void publish(PhoneStream.Frame frame) {
        boolean request = false;
        for (var viewer : viewers) request |= viewer.offer(frame);
        if (request && avc != null) avc.requestKeyFrame();
    }

    // Keep the last change even if the display stops updating before the next send slot.
    private void queueJpeg(ImageReader source) {
        if (closed || source != reader) return;
        var image = source.acquireLatestImage();
        if (image == null) return;
        if (pending != null) {
            pending.close();
            pending = image;
            return;
        }
        pending = image;
        int fps = profile.fps();
        for (var viewer : viewers) fps = Math.min(fps, viewer.jpegFps());
        long wait = lastFrame + 1_000_000_000L / fps - SystemClock.elapsedRealtimeNanos();
        if (wait <= 0) encode();
        else capture.postDelayed(encodePending, (wait + 999_999) / 1_000_000);
    }

    private void encode() {
        try (Image image = pending) {
            pending = null;
            if (closed || image == null) return;
            int quality = profile.quality();
            for (var viewer : viewers) quality = Math.min(quality, viewer.quality());
            lastFrame = SystemClock.elapsedRealtimeNanos();
            int width = image.getWidth(), height = image.getHeight();
            Image.Plane plane = image.getPlanes()[0];
            ByteBuffer sourceBytes = plane.getBuffer();
            int rowBytes = width * 4;
            ByteBuffer pixels = sourceBytes;
            if (plane.getRowStride() != rowBytes) {
                if (packed == null) packed = ByteBuffer.allocate(rowBytes * height);
                pixels = packed;
                pixels.clear();
                for (int row = 0; row < height; row++) {
                    int start = row * plane.getRowStride();
                    sourceBytes.limit(start + rowBytes);
                    sourceBytes.position(start);
                    pixels.put(sourceBytes);
                }
                pixels.flip();
            }
            if (bitmap == null) bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
            bitmap.copyPixelsFromBuffer(pixels);
            bytes.reset();
            if (bitmap.compress(Bitmap.CompressFormat.JPEG, quality, bytes) && !closed && bytes.size() <= Wire.MAX_FRAME - Wire.PACKET_HEADER)
                publish(jpeg = new PhoneStream.Frame(geometry, width, height, System.currentTimeMillis(), bytes.toByteArray(), false, true, 0));
        } catch (RuntimeException ignored) { /* A frame may be invalidated while the phone rotates. */ }
    }

    @Override public void close() {
        if (closed) return;
        closed = true;
        projection.unregisterCallback(callback);
        capture.post(() -> {
            for (var viewer : viewers) viewer.close();
            viewers.clear();
            if (display != null) { display.release(); display = null; }
            detach();
            projection.stop();
            encoder.quitSafely();
        });
    }
}
