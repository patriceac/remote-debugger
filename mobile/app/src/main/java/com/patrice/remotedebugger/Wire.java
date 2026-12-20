package com.patrice.remotedebugger;

import org.json.JSONException;
import org.json.JSONObject;
import org.json.JSONTokener;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.util.Base64;

import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

final class Wire {
    static final int MAX_FRAME = 4 * 1024 * 1024;
    static final int PACKET_HEADER = 25;

    record Packet(int kind, long sequence, byte[] payload) {}

    static JSONObject json(Object... fields) {
        var object = new JSONObject();
        try {
            for (int i = 0; i < fields.length; i += 2) object.put((String) fields[i], fields[i + 1]);
        } catch (JSONException e) {
            throw new IllegalArgumentException(e);
        }
        return object;
    }

    static JSONObject object(Object value) throws IOException {
        if (value instanceof JSONObject result) return result;
        throw new IOException("Unexpected response from the remote device.");
    }

    static void write(DataOutputStream output, Object message) throws IOException {
        byte[] body = utf8(message.toString());
        if (body.length < 1 || body.length > MAX_FRAME) throw new IOException("Invalid message size.");
        output.writeInt(body.length);
        output.write(body);
        output.flush();
    }

    static Object read(DataInputStream input) throws IOException {
        byte[] body = new byte[frameSize(input, 1)];
        input.readFully(body);
        try {
            var parser = new JSONTokener(new String(body, StandardCharsets.UTF_8));
            Object value = parser.nextValue();
            if (parser.nextClean() != 0) throw new IOException("Unexpected data after the message.");
            return value;
        } catch (JSONException e) {
            throw new IOException("Invalid response from the remote device.", e);
        }
    }

    static Packet readPacket(DataInputStream input) throws IOException {
        int size = frameSize(input, PACKET_HEADER);
        int kind = input.readUnsignedByte();
        if (kind < 1 || kind > 4) throw new IOException("Unknown screen packet.");
        long sequence = input.readLong();
        input.readLong(); // Capture timestamp
        input.readDouble(); // Capture and encode duration
        byte[] payload = new byte[size - PACKET_HEADER];
        input.readFully(payload);
        if (LatencyTrace.enabled && (kind == 1 || kind == 4)) LatencyTrace.mark("receive", sequence, System.identityHashCode(payload));
        return new Packet(kind, sequence, payload);
    }

    static void writePacket(DataOutputStream output, int kind, long sequence, long captured, long encodeUs, byte[] payload) throws IOException {
        if (payload.length > MAX_FRAME - PACKET_HEADER) throw new IOException("Invalid screen packet size.");
        output.writeInt(PACKET_HEADER + payload.length);
        output.writeByte(kind);
        output.writeLong(sequence);
        output.writeLong(captured);
        output.writeDouble(encodeUs / 1000.0);
        if (kind == 2) LatencyTrace.mark("encodeUs", sequence, encodeUs);
        output.write(payload);
        output.flush();
    }

    private static int frameSize(DataInputStream input, int minimum) throws IOException {
        int length = input.readInt();
        if (length < minimum || length > MAX_FRAME) throw new IOException("Invalid message size.");
        return length;
    }

    static byte[] utf8(String value) { return value.getBytes(StandardCharsets.UTF_8); }
    static String base64(byte[] value) { return Base64.getEncoder().encodeToString(value); }
    static byte[] unbase64(String value) { return Base64.getDecoder().decode(value); }

    static byte[] sha256(byte[] value) throws GeneralSecurityException {
        return MessageDigest.getInstance("SHA-256").digest(value);
    }

    static String hash(String value) throws GeneralSecurityException { return hex(sha256(utf8(value))); }

    static byte[] hmac(byte[] key, byte[] value) throws GeneralSecurityException {
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(new SecretKeySpec(key, "HmacSHA256"));
        return mac.doFinal(value);
    }

    static String hex(byte[] value) {
        char[] result = new char[value.length * 2];
        String alphabet = "0123456789ABCDEF";
        for (int i = 0; i < value.length; i++) {
            result[i * 2] = alphabet.charAt((value[i] & 255) >>> 4);
            result[i * 2 + 1] = alphabet.charAt(value[i] & 15);
        }
        return new String(result);
    }

    static byte[] unhex(String value) {
        if (!value.matches("(?:[0-9A-Fa-f]{2})+")) throw new IllegalArgumentException("Invalid hexadecimal value.");
        byte[] result = new byte[value.length() / 2];
        for (int i = 0; i < result.length; i++) result[i] = (byte) Integer.parseInt(value.substring(i * 2, i * 2 + 2), 16);
        return result;
    }

    static boolean hashValue(String value) { return value != null && value.matches("[0-9A-Fa-f]{64}"); }
}
