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
import android.view.WindowManager;

import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.util.UUID;

final class PhoneCapture implements AutoCloseable {
    record Geometry(int width, int height, String id) {
        JSONObject json() { return Wire.json("x", 0, "y", 0, "width", width, "height", height, "layoutId", id); }
        boolean contains(int x, int y) { return x >= 0 && y >= 0 && x < width && y < height; }
    }
    record Frame(Geometry geometry, int width, int height, long captured, byte[] jpeg) {}

    private final MediaProjection projection;
    private final HandlerThread encoder = new HandlerThread("rd-phone-capture");
    private final Handler capture;
    private final int density;
    private final MediaProjection.Callback callback;
    private VirtualDisplay display;
    private ImageReader reader;
    private volatile Geometry geometry;
    private volatile Frame latest;
    private volatile boolean closed;
    private long lastFrame;

    PhoneCapture(Context context, MediaProjection projection, Runnable stopped) {
        this.projection = projection;
        density = context.getResources().getDisplayMetrics().densityDpi;
        var bounds = context.getSystemService(WindowManager.class).getMaximumWindowMetrics().getBounds();
        encoder.start();
        capture = new Handler(encoder.getLooper());
        callback = new MediaProjection.Callback() {
            @Override public void onCapturedContentResize(int width, int height) {
                capture.post(() -> resizeOrStop(width, height, stopped));
            }
            @Override public void onStop() { stopped.run(); }
        };
        projection.registerCallback(callback, new Handler(Looper.getMainLooper()));
        capture.post(() -> resizeOrStop(bounds.width(), bounds.height(), stopped));
    }

    Frame latest() { return latest; }
    Geometry geometry() { return geometry; }

    private void resizeOrStop(int width, int height, Runnable stopped) {
        try { if (!closed) resize(width, height); }
        catch (RuntimeException error) { stopped.run(); }
    }

    private void resize(int width, int height) {
        if (width <= 0 || height <= 0) return;
        if (geometry != null && geometry.width() == width && geometry.height() == height) return;
        double scale = Math.min(1, 1440d / Math.max(width, height));
        int encodedWidth = Math.max(1, (int) Math.round(width * scale));
        int encodedHeight = Math.max(1, (int) Math.round(height * scale));
        var next = ImageReader.newInstance(encodedWidth, encodedHeight, PixelFormat.RGBA_8888, 3);
        var layout = new Geometry(width, height, UUID.randomUUID().toString());
        try {
            if (display == null) {
                display = projection.createVirtualDisplay("Remote Debugger", encodedWidth, encodedHeight, density,
                        DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, next.getSurface(), null, capture);
                if (display == null) throw new IllegalStateException("The phone could not share its screen.");
            } else {
                display.resize(encodedWidth, encodedHeight, density);
                display.setSurface(next.getSurface());
            }
        } catch (RuntimeException error) { next.close(); throw error; }
        if (reader != null) reader.close();
        latest = null;
        lastFrame = 0;
        geometry = layout;
        reader = next;
        next.setOnImageAvailableListener(source -> encode(source, layout), capture);
        encode(next, layout);
    }

    private void encode(ImageReader source, Geometry layout) {
        if (closed || source != reader) return;
        try (Image image = source.acquireLatestImage()) {
            long now = SystemClock.elapsedRealtime();
            if (image == null || now - lastFrame < 83) return;
            lastFrame = now;
            int width = image.getWidth(), height = image.getHeight();
            Image.Plane plane = image.getPlanes()[0];
            ByteBuffer sourceBytes = plane.getBuffer();
            int rowBytes = width * 4;
            ByteBuffer pixels = sourceBytes;
            if (plane.getRowStride() != rowBytes) {
                pixels = ByteBuffer.allocate(rowBytes * height);
                for (int row = 0; row < height; row++) {
                    int start = row * plane.getRowStride();
                    sourceBytes.limit(start + rowBytes);
                    sourceBytes.position(start);
                    pixels.put(sourceBytes);
                }
                pixels.flip();
            }
            Bitmap bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
            try {
                bitmap.copyPixelsFromBuffer(pixels);
                var bytes = new ByteArrayOutputStream();
                if (bitmap.compress(Bitmap.CompressFormat.JPEG, 76, bytes) && !closed && bytes.size() <= Wire.MAX_FRAME - Wire.PACKET_HEADER)
                    latest = new Frame(layout, width, height, System.currentTimeMillis(), bytes.toByteArray());
            } finally { bitmap.recycle(); }
        } catch (RuntimeException ignored) { /* A frame may be invalidated while the phone rotates. */ }
    }

    @Override public void close() {
        if (closed) return;
        closed = true;
        latest = null;
        projection.unregisterCallback(callback);
        capture.post(() -> {
            if (display != null) display.release();
            if (reader != null) reader.close();
            projection.stop();
            encoder.quitSafely();
        });
    }
}
