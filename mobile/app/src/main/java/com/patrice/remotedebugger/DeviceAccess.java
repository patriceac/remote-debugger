package com.patrice.remotedebugger;

import android.content.Context;

import org.json.JSONObject;

import java.io.IOException;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.time.Instant;
import java.util.Locale;
import java.util.concurrent.TimeUnit;

import okhttp3.MediaType;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.RequestBody;

/** A fresh decision is mandatory for each new private session, including direct routes. */
final class DeviceAccess {
    static final long INTERVAL_MS = 10_000, GRACE_MS = 25_000;
    private static final OkHttpClient HTTP = new OkHttpClient.Builder()
            .followRedirects(false).followSslRedirects(false).retryOnConnectionFailure(false)
            .callTimeout(3, TimeUnit.SECONDS).build();

    static final class Denied extends IOException implements UiError {
        final boolean own, revoked;
        Denied(boolean own, boolean revoked) { this.own = own; this.revoked = revoked; }
        @Override public String text(Context context) { return context.getString(R.string.device_unpaired); }
    }

    static void decision(int status, boolean own) throws IOException {
        if (status == 204) return;
        // A 403 may concern another controller. Only the exact receiver's 410 revokes its enrollment.
        if (status == 410 || status == 403) throw new Denied(status == 410 && own, status == 410);
        throw new UiError.Io(R.string.relay_http_error, status);
    }

    static String proofMessage(String path, byte[] body, String time, String nonce, String sessionKey) throws Exception {
        return String.join("\n", "RD.Device.1", body == null ? "GET" : "POST", path,
                Wire.hex(Wire.sha256(body == null ? new byte[0] : body)), time, nonce, sessionKey);
    }

    static Request.Builder request(URI origin, PhoneAccess.ReceiverIdentity device, String path,
                                   byte[] body, String sessionKey) throws Exception {
        String time = Long.toString(Instant.now().getEpochSecond()), nonce = DesktopTransport.nonce();
        var request = new Request.Builder().url(origin.resolve(path).toString())
                .header("X-Device-Certificate", Wire.base64(device.certificate().getEncoded()))
                .header("X-Device-Time", time).header("X-Device-Nonce", nonce)
                .header("X-Device-Signature", device.sign(proofMessage(path, body, time, nonce, sessionKey)));
        if (!sessionKey.isEmpty()) request.header("X-Session-Key", sessionKey);
        if (body != null) request.post(RequestBody.create(body, MediaType.get("application/json")));
        return request;
    }

    static Request.Builder request(PhoneAccess.Relay relay, String path, byte[] body) throws Exception {
        return request(relay.origin(), relay.device(), path, body, "");
    }

    static void require(PhoneAccess.Identity identity, String peer, String mobileKey, String controller,
                        String discovery) throws Exception {
        var request = accessRequest(identity, peer, mobileKey, controller, discovery);
        try (var result = HTTP.newCall(request).execute()) {
            decision(result.code(), peer == null);
        }
    }

    static Request accessRequest(PhoneAccess.Identity identity, String peer, String mobileKey, String controller,
                                 String discovery) throws Exception {
        boolean own = peer == null;
        String fingerprint = own ? identity.relay().device().fingerprint() : peer;
        if (!Wire.hashValue(fingerprint)) throw new UiError.Io(R.string.remote_identity_unverified);
        var body = Wire.json("fingerprint", fingerprint.toUpperCase(Locale.ROOT), "mobile", mobileKey != null);
        if (own && mobileKey != null) body.put("controllerKeySha256", mobileKey);
        if (controller != null) body.put("controllerFingerprint", controller);
        if (discovery != null) body.put("discovery", discovery);
        byte[] bytes = Wire.utf8(body.toString());
        boolean checkingControl = mobileKey != null && controller == null && discovery == null;
        var builder = checkingControl ? DesktopTransport.controllerRequest(identity, "/v1/access", bytes)
                : request(identity.relay(), "/v1/access", bytes);
        return builder.header("Cache-Control", "no-store").build();
    }

    static String discovery(PhoneAccess.Identity identity) throws Exception {
        return exchange(DesktopTransport.controllerRequest(identity, "/v1/discover", Wire.utf8("{}")), "ticket");
    }

    static String grant(PhoneAccess.Identity identity, String fingerprint) throws Exception {
        if (!Wire.hashValue(fingerprint) || fingerprint.equalsIgnoreCase(identity.relay().device().fingerprint()))
            throw new UiError.Io(R.string.remote_identity_unverified);
        byte[] body = Wire.utf8(Wire.json("fingerprint", fingerprint.toUpperCase(Locale.ROOT)).toString());
        return exchange(DesktopTransport.controllerRequest(identity, "/v1/grant", body), "ticket");
    }

    static String accept(PhoneAccess.Relay relay, String ticket, String mobileKey) throws Exception {
        if (!ticket.matches("[A-F0-9]{64}")) throw new UiError.Io(R.string.invalid_pairing_code);
        var payload = Wire.json("ticket", ticket, "mobile", mobileKey != null);
        if (mobileKey != null) payload.put("controllerKeySha256", mobileKey);
        byte[] body = Wire.utf8(payload.toString());
        return exchange(request(relay, "/v1/accept", body), "controllerFingerprint");
    }

    private static String exchange(Request.Builder request, String field) throws Exception {
        try (var result = HTTP.newCall(request.header("Cache-Control", "no-store").build()).execute()) {
            if (result.code() != 200 || result.body() == null) throw new UiError.Io(R.string.pairing_verification_failed);
            byte[] data = result.body().byteStream().readNBytes(1025);
            if (data.length > 1024) throw new UiError.Io(R.string.pairing_verification_failed);
            String value = new JSONObject(new String(data, StandardCharsets.UTF_8)).getString(field);
            if (!value.matches("[A-F0-9]{64}")) throw new UiError.Io(R.string.pairing_verification_failed);
            return value;
        }
    }
}
