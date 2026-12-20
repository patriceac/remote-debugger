package com.patrice.remotedebugger;

import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.os.Bundle;
import android.os.Handler;
import android.view.Surface;

import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.Arrays;

/** Owned by the projection's capture handler, including all codec callbacks. */
final class PhoneAvc extends MediaCodec.Callback implements AutoCloseable {
    interface Listener {
        void frame(byte[] annexB, boolean keyFrame, long encodeUs);
        void failed();
    }

    private final Listener listener;
    private final Packets packets = new Packets();
    private MediaCodec codec;
    private Surface surface;

    // High allows CABAC to compress large screen changes. Retry the same encoder
    // with its default profile if the advertised format fails to start.
    static int[] highLevels(PhoneStream.Profile profile) {
        if (profile.route() != ConnectionRoute.WAN) return new int[]{0};
        // At 60 fps keep High compression or retry the regular 30 fps profile in PhoneCapture.
        if (profile.fps() > 30) return new int[]{MediaCodecInfo.CodecProfileLevel.AVCLevel32};
        return new int[]{profile.edge() <= 720 ? MediaCodecInfo.CodecProfileLevel.AVCLevel31
                : MediaCodecInfo.CodecProfileLevel.AVCLevel4, 0};
    }

    PhoneAvc(Handler handler, int width, int height, PhoneStream.Profile profile, Listener listener) throws IOException {
        this.listener = listener;
        var type = MediaFormat.MIMETYPE_VIDEO_AVC;
        var format = MediaFormat.createVideoFormat(type, width, height);
        format.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
        format.setInteger(MediaFormat.KEY_FRAME_RATE, profile.fps());
        format.setFloat(MediaFormat.KEY_MAX_FPS_TO_ENCODER, profile.fps());
        format.setInteger(MediaFormat.KEY_BIT_RATE, profile.bitrate());
        format.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2);
        format.setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0);
        format.setInteger(MediaFormat.KEY_LATENCY, 0);
        format.setInteger(MediaFormat.KEY_PRIORITY, 0);
        format.setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 2_000_000L);
        for (var info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
            if (!info.isEncoder() || !info.isHardwareAccelerated() || info.isAlias() ||
                    !Arrays.asList(info.getSupportedTypes()).contains(type)) continue;
            for (int level : highLevels(profile)) try {
                var caps = info.getCapabilitiesForType(type);
                var settings = new MediaFormat(format);
                if (level != 0) {
                    settings.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileHigh);
                    settings.setInteger(MediaFormat.KEY_LEVEL, level);
                    // Avoid near-lossless bursts after sustained low-detail motion.
                    if (caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_QpBounds))
                        settings.setInteger(MediaFormat.KEY_VIDEO_QP_MIN, profile.edge() <= 720 ? 26 : 18);
                }
                int cbr = MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR;
                if (caps.getEncoderCapabilities().isBitrateModeSupported(cbr))
                    settings.setInteger(MediaFormat.KEY_BITRATE_MODE, cbr);
                if (!caps.isFormatSupported(settings)) continue;
                codec = MediaCodec.createByCodecName(info.getName());
                codec.setCallback(this, handler);
                codec.configure(settings, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
                surface = codec.createInputSurface();
                codec.start();
                LatencyTrace.mark("avcConfig", level, settings.getInteger(MediaFormat.KEY_VIDEO_QP_MIN, -1));
                LatencyTrace.mark("avcRate", profile.fps(), profile.bitrate());
                return;
            } catch (IOException | RuntimeException unsupported) { close(); }
        }
        throw new IOException("No compatible hardware AVC encoder.");
    }

    Surface surface() { return surface; }
    void requestKeyFrame() { parameter(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0); }
    void setBitrate(int bitsPerSecond) { parameter(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitsPerSecond); }

    private void parameter(String key, int value) {
        if (codec == null) return;
        var parameters = new Bundle();
        parameters.putInt(key, value);
        try { codec.setParameters(parameters); }
        catch (RuntimeException error) { fail(); }
    }

    @Override public void onInputBufferAvailable(MediaCodec sender, int index) { /* Surface input. */ }
    @Override public void onError(MediaCodec sender, MediaCodec.CodecException error) {
        if (sender == codec) fail();
    }

    @Override public void onOutputFormatChanged(MediaCodec sender, MediaFormat format) {
        if (sender != codec) return;
        try {
            for (String key : new String[]{"csd-0", "csd-1"}) {
                var data = format.getByteBuffer(key);
                if (data != null && data.hasRemaining()) packets.accept(data);
            }
        } catch (RuntimeException error) { fail(); }
    }

    @Override public void onOutputBufferAvailable(MediaCodec sender, int index, MediaCodec.BufferInfo info) {
        if (sender != codec) return;
        try {
            Packet packet;
            try {
                if ((info.flags & (MediaCodec.BUFFER_FLAG_PARTIAL_FRAME | MediaCodec.BUFFER_FLAG_END_OF_STREAM)) != 0)
                    throw new IllegalStateException("Incomplete AVC output");
                if (info.size == 0) return;
                var buffer = sender.getOutputBuffer(index);
                if (buffer == null) throw new IllegalStateException("Unavailable AVC output");
                buffer.position(info.offset).limit(info.offset + info.size);
                packet = packets.accept(buffer);
            } finally { sender.releaseOutputBuffer(index, false); }
            if (packet != null) listener.frame(packet.data(), packet.keyFrame(),
                    encodeTimeUs(System.nanoTime() / 1000, info.presentationTimeUs));
        } catch (RuntimeException error) { fail(); }
    }

    // Surface timestamps normally share the monotonic clock. Ignore codec-relative timestamps.
    static long encodeTimeUs(long nowUs, long presentationUs) {
        long age = nowUs - presentationUs;
        return presentationUs > 0 && age >= 0 && age < 5_000_000 ? age : 0;
    }

    private void fail() {
        try { listener.failed(); }
        finally { close(); }
    }

    @Override public void close() {
        var active = codec;
        codec = null;
        if (active != null) try { active.release(); } catch (RuntimeException ignored) { }
        if (surface != null) { surface.release(); surface = null; }
    }

    record Packet(byte[] data, boolean keyFrame) {}

    /** Codec config may arrive as two CSD buffers, a single config buffer, or inline on an IDR. */
    static final class Packets {
        private static final int LIMIT = Wire.MAX_FRAME - Wire.PACKET_HEADER;
        private byte[] sps, pps;
        private boolean started, lengthPrefixed;

        Packet accept(ByteBuffer encoded) {
            byte[] data = annexB(encoded.slice());
            boolean hasSps = false, hasPps = false;
            for (int start = 0; start < data.length;) {
                int header = start + prefix(data, start);
                int type = data[header] & 31;
                if (type == 1) return started ? new Packet(data, false) : null;
                if (type == 5) {
                    if (sps == null || pps == null) throw new IllegalArgumentException("Missing AVC parameters");
                    if (!hasSps || !hasPps) {
                        int size = sps.length + pps.length + data.length;
                        if (size > LIMIT) throw new IllegalArgumentException("Oversized AVC keyframe");
                        data = ByteBuffer.allocate(size).put(sps).put(pps).put(data).array();
                    }
                    started = true;
                    return new Packet(data, true);
                }
                int end = header + 1;
                while (end < data.length && prefix(data, end) == 0) end++;
                if (type == 7) { sps = Arrays.copyOfRange(data, start, end); hasSps = true; }
                if (type == 8) { pps = Arrays.copyOfRange(data, start, end); hasPps = true; }
                start = end;
            }
            return null;
        }

        private static int prefix(byte[] b, int i) {
            if (i + 3 >= b.length || b[i] != 0 || b[i + 1] != 0) return 0;
            if (b[i + 2] == 1) return 3;
            return i + 4 < b.length && b[i + 2] == 0 && b[i + 3] == 1 ? 4 : 0;
        }

        private byte[] annexB(ByteBuffer source) {
            int size = source.remaining();
            if (size == 0 || size > LIMIT) throw new IllegalArgumentException("Invalid AVC packet size");
            byte[] data = new byte[size];
            source.get(data);
            // Lengths 256..511 would otherwise look like a three-byte start code.
            int marker = prefix(data, 0);
            if (marker == 4 || marker == 3 && !lengthPrefixed) return data;
            // Some encoders return four-byte NAL lengths. Replace them in place.
            var lengths = ByteBuffer.wrap(data);
            while (lengths.hasRemaining()) {
                if (lengths.remaining() < 5) throw new IllegalArgumentException("Incomplete AVC NAL");
                int length = lengths.getInt();
                if (length <= 0 || length > lengths.remaining()) throw new IllegalArgumentException("Invalid AVC length");
                lengths.putInt(lengths.position() - 4, 1);
                lengths.position(lengths.position() + length);
            }
            lengthPrefixed = true;
            return data;
        }
    }
}
