package com.patrice.remotedebugger;

import org.json.JSONObject;

import java.io.IOException;
import java.net.URI;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.time.Instant;
import java.util.Locale;
import java.util.concurrent.TimeUnit;

import okhttp3.MediaType;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.RequestBody;

/** One transient enrollment attempt. Never accept an address or credentials from the scanner. */
final class PhonePairing {
    private static final URI BOOTSTRAP = URI.create("https://remote-debugger-relay.pmelekian.workers.dev/");
    private static final String QR = "RDPAIR1:";
    private static final OkHttpClient HTTP = new OkHttpClient.Builder()
            .followRedirects(false).followSslRedirects(false).retryOnConnectionFailure(false)
            .callTimeout(10, TimeUnit.SECONDS).build();

    record Offer(String value, long expiresUnix) {}
    record Status(String state, String name, String digits, long expiresUnix, String publicKey,
                  String encryptionKey, String challenge, JSONObject envelope) {}
    static final class Failure extends IOException {
        private final int code;
        Failure(int code) { super("Pairing request failed (" + code + ")"); this.code = code; }
        int code() { return code; }
    }

    private final String secret = DesktopTransport.nonce();
    private final PhoneAccess access;
    private final PhoneAccess.Identity controller;
    private final String deviceName;
    private volatile JSONObject request;
    private volatile boolean cancelled;

    PhonePairing(PhoneAccess access, PhoneAccess.Identity controller, String deviceName) {
        this.access = access;
        this.controller = controller;
        this.deviceName = deviceName;
    }

    Offer start() throws Exception {
        if (controller != null) throw new Failure(403);
        request = new JSONObject(new String(access.request(), StandardCharsets.UTF_8));
        var result = post("start", Wire.json("secret", secret, "name", deviceName,
                "fingerprint", PhoneAccess.receiverIdentity().fingerprint(),
                "publicKey", request.getString("publicKey"), "encryptionKey", request.getString("encryptionKey")));
        String code = result.getString("code");
        if (!code.matches("[0-9]{6}")) throw new Failure(400);
        return new Offer(code, result.getLong("expiresUnix"));
    }

    static String qrToken(String text) throws Failure {
        if (text == null || !text.startsWith(QR) || !text.substring(QR.length()).matches("[0-9A-F]{64}"))
            throw new Failure(400);
        return text.substring(QR.length());
    }

    void scan(String text) throws Exception {
        if (request == null) throw new Failure(409);
        post("scan", Wire.json("secret", secret, "token", qrToken(text)));
    }

    Offer invite() throws Exception {
        return offer("invite", Wire.json("secret", secret, "name", deviceName), QR);
    }

    Offer installer() throws Exception {
        requireController();
        return offer("installer", Wire.json(), controller.relay().origin().resolve("/install#").toString());
    }

    private Offer offer(String action, JSONObject body, String prefix) throws Exception {
        requireController();
        var result = post(action, body);
        String token = result.getString("token");
        if (!token.matches("[0-9A-F]{64}")) throw new Failure(400);
        return new Offer(prefix + token, result.getLong("expiresUnix"));
    }

    void claim(String code) throws Exception {
        requireController();
        if (!code.matches("[0-9]{6}")) throw new Failure(400);
        post("claim", Wire.json("secret", secret, "name", deviceName, "code", code));
    }

    static String digits(String signing, String exchange, String challenge) throws Exception {
        byte[] digest = Wire.sha256(Wire.utf8("RD.Pair.1|" + signing + "|" + exchange + "|" + challenge));
        long number = Integer.toUnsignedLong(ByteBuffer.wrap(digest).getInt());
        return String.format(Locale.ROOT, "%04d", number % 10000);
    }

    Status poll() throws Exception {
        var result = post(controller == null ? "status" : "poll", Wire.json("secret", secret));
        String state = result.getString("state");
        if (state.equals("waiting")) return new Status(state, "", "", 0, "", "", "", null);
        if (state.equals("approved") && controller == null && request != null)
            return new Status(state, "", "", 0, "", "", "", result.getJSONObject("envelope"));
        if (!state.equals("matched")) throw new Failure(409);
        String signing = result.getString("publicKey"), exchange = result.getString("encryptionKey");
        String challenge = result.getString("challenge"), name = result.getString("name");
        if (!Wire.hashValue(challenge) || signing.length() != 124 || exchange.length() != 124 || signing.equals(exchange)
                || name.isBlank() || name.length() > 64 || name.chars().anyMatch(Character::isISOControl))
            throw new Failure(400);
        if (controller == null && (request == null || !signing.equals(request.getString("publicKey"))
                || !exchange.equals(request.getString("encryptionKey")))) throw new Failure(409);
        return new Status(state, name, digits(signing, exchange, challenge), result.getLong("expiresUnix"),
                signing, exchange, challenge, null);
    }

    void approve(Status match) throws Exception {
        requireController();
        if (!match.state().equals("matched") || match.expiresUnix() <= Instant.now().getEpochSecond())
            throw new Failure(410);
        var envelope = PhoneAccess.approveReceiver(controller, match.publicKey(), match.encryptionKey());
        post("approve", Wire.json("secret", secret, "challenge", match.challenge(), "envelope", envelope));
    }

    PhoneAccess.Identity accept(Status approved) throws Exception {
        if (cancelled || controller != null || request == null || !approved.state().equals("approved"))
            throw new Failure(409);
        return access.enrollReceiver(approved.envelope(), BOOTSTRAP);
    }

    void cancel() throws Exception {
        cancelled = true;
        post("cancel", Wire.json("secret", secret));
    }

    private void requireController() throws Failure {
        if (controller == null || !controller.canControl() || controller.relay() == null
                || controller.expires() <= Instant.now().getEpochSecond()) throw new Failure(403);
    }

    private JSONObject post(String action, JSONObject payload) throws Exception {
        boolean cancel = action.equals("cancel");
        if (cancelled && !cancel) throw new Failure(410);
        String path = "/v1/pair/" + action;
        byte[] data = Wire.utf8(payload.toString());
        Request.Builder builder;
        if (controller != null && !cancel) {
            requireController();
            builder = DesktopTransport.controllerRequest(controller, path + "?sha256=" + Wire.hex(Wire.sha256(data)));
        } else {
            var origin = controller == null ? BOOTSTRAP : controller.relay().origin();
            builder = new Request.Builder().url(origin.resolve(path).toString());
        }
        var http = builder.post(RequestBody.create(data, MediaType.get("application/json"))).build();
        try (var response = HTTP.newCall(http).execute()) {
            if (!response.isSuccessful()) throw new Failure(response.code());
            var body = response.body();
            if (body == null || body.contentLength() > 16384) throw new Failure(502);
            byte[] bytes = body.byteStream().readNBytes(16385);
            if (bytes.length > 16384) throw new Failure(502);
            return new JSONObject(new String(bytes, StandardCharsets.UTF_8));
        }
    }
}
