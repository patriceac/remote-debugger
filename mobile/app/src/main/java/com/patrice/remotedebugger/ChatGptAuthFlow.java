package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.math.BigInteger;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.security.KeyFactory;
import java.security.SecureRandom;
import java.security.Signature;
import java.security.spec.RSAPublicKeySpec;
import java.util.Arrays;
import java.util.Base64;
import java.util.List;
import java.util.Set;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;

import okhttp3.FormBody;
import okhttp3.HttpUrl;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okio.Okio;

/** Local-client flow using the browser for consent, with the PKCE verifier kept on this phone. */
final class ChatGptAuthFlow implements AutoCloseable {
    private static final String ISSUER = "https://auth.openai.com", RESOURCE = "https://api.openai.com/v1";
    private static final String INITIAL = "dynamic_agent_client", PATH = "/auth/callback";
    private static final String DIRECT = "chatgpt.tokens.use.direct";
    private static final Set<String> INVALID = Set.of("invalid_grant", "invalid_refresh_token", "token_expired",
            "refresh_token_expired", "refresh_token_invalidated", "refresh_token_reused", "invalid_client");
    private static final OkHttpClient HTTP = new OkHttpClient.Builder().followRedirects(false)
            .retryOnConnectionFailure(false).callTimeout(20, TimeUnit.SECONDS).build();
    private static final SecureRandom RANDOM = new SecureRandom();
    private final String state = random(), nonce = random(), verifier = random();
    private volatile ServerSocket listener;
    private volatile boolean closed;

    record Grant(String client, String code) {}

    JSONObject authorize(String host, JSONObject previous, String returnText, Consumer<String> launch) throws Exception {
        listener = new ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"));
        if (closed) throw new IOException();
        String redirect = "http://127.0.0.1:" + listener.getLocalPort() + PATH;
        launch.accept(url(host, previous, redirect).toString());
        var grant = receive(previous.optString("client_id"), returnText);
        listener.close();
        if (closed) throw new IOException();
        JSONObject jwks = request(new Request.Builder().url(ISSUER + "/.well-known/jwks.json").build());
        if (closed) throw new IOException();
        var body = form(grant.client()).add("grant_type", "authorization_code").add("code", grant.code())
                .add("code_verifier", verifier).add("redirect_uri", redirect);
        JSONObject token = exchange(body);
        String id = token.getString("id_token");
        JSONObject claims = verify(id, grant.client(), nonce, jwks.getJSONArray("keys"));
        String subject = claims.getString("sub");
        if (!subject.equals(previous.optString("sub", subject))) throw new IOException();
        var profile = Wire.json("client_id", grant.client(), "sub", subject, "id_token", id,
                "email", claims.optString("email", "ChatGPT"));
        return credentials(profile, token);
    }

    HttpUrl url(String host, JSONObject previous, String redirect) throws Exception {
        boolean first = !previous.has("client_id");
        var url = HttpUrl.get(ISSUER + "/api/accounts/authorize").newBuilder()
                .addQueryParameter("client_id", previous.optString("client_id", INITIAL))
                .addQueryParameter("ext_agent_host_id", host).addQueryParameter("response_type", "code")
                .addQueryParameter("redirect_uri", redirect).addQueryParameter("resource", RESOURCE)
                .addQueryParameter("scope", "openid profile email offline_access resource.invoke " + DIRECT)
                .addQueryParameter("state", state).addQueryParameter("nonce", nonce)
                .addQueryParameter("code_challenge_method", "S256")
                .addQueryParameter("code_challenge", encode(Wire.sha256(Wire.utf8(verifier))));
        if (first) url.addQueryParameter("agent_name_hint", "Remote Debugger");
        if (previous.has("id_token")) url.addQueryParameter("id_token_hint", previous.optString("id_token"));
        if (previous.has("scope") && !allowed(previous)) url.addQueryParameter("prompt", "consent");
        return url.build();
    }

    private Grant receive(String saved, String text) throws IOException {
        long end = System.nanoTime() + TimeUnit.MINUTES.toNanos(10);
        while (!closed) {
            long left = TimeUnit.NANOSECONDS.toMillis(end - System.nanoTime());
            if (left <= 0) throw new SocketTimeoutException();
            listener.setSoTimeout((int) left);
            try (var socket = listener.accept()) {
                socket.setSoTimeout(2000);
                String[] line;
                try {
                    var in = Okio.buffer(Okio.source(socket));
                    line = in.readUtf8LineStrict(8192).split(" ");
                    int headers = 0;
                    while (!in.readUtf8LineStrict(8192).isEmpty() && ++headers < 64) {}
                    if (headers == 64) continue;
                } catch (IOException ignored) { continue; }
                if (line.length != 3 || !"GET".equals(line[0])) continue;
                try {
                    Grant grant = callback(line[1], state, saved);
                    if (grant != null) return grant;
                } finally {
                    try {
                        socket.getOutputStream().write(Wire.utf8("HTTP/1.1 200 OK\r\nCache-Control: no-store\r\n"
                                + "Referrer-Policy: no-referrer\r\nContent-Type: text/plain; charset=UTF-8\r\n"
                                + "Connection: close\r\n\r\n" + text));
                    } catch (IOException ignored) { /* The browser may already have returned to the app. */ }
                }
            }
        }
        throw new IOException();
    }

    // Ignore unrelated browser requests. Never exchange an unbound code or switch an existing client.
    static Grant callback(String target, String expected, String saved) throws IOException {
        if (!target.startsWith(PATH + "?")) return null;
        HttpUrl url = HttpUrl.parse("http://127.0.0.1" + target);
        if (url == null || !url.queryParameterValues("state").equals(List.of(expected))) return null;
        if (url.queryParameterNames().contains("error")) {
            if ("access_denied".equals(url.queryParameter("error"))) throw new ChatGptAuth.PlanDenied();
            throw new IOException();
        }
        String client = url.queryParameterNames().contains("client_id") ? url.queryParameter("client_id") : saved;
        String code = url.queryParameter("code");
        if (client == null || client.isBlank() || INITIAL.equals(client) || !saved.isEmpty() && !saved.equals(client)
                || code == null || code.isBlank() || url.queryParameterValues("client_id").size() > 1
                || url.queryParameterValues("code").size() != 1
                || url.queryParameterNames().contains("iss") && !List.of(ISSUER).equals(url.queryParameterValues("iss")))
            throw new IOException();
        return new Grant(client, code);
    }

    @Override public void close() {
        closed = true;
        try { if (listener != null) listener.close(); } catch (IOException ignored) {}
    }

    static JSONObject refresh(JSONObject profile) throws Exception {
        if (profile.optString("refresh_token").isBlank()) throw new ChatGptAuth.SignInRequired();
        var body = form(profile.getString("client_id")).add("grant_type", "refresh_token")
                .add("refresh_token", profile.getString("refresh_token"));
        return credentials(profile, exchange(body));
    }

    private static FormBody.Builder form(String client) {
        return new FormBody.Builder().add("client_id", client).add("resource", RESOURCE);
    }

    private static JSONObject exchange(FormBody.Builder form) throws Exception {
        return request(new Request.Builder().url(ISSUER + "/api/accounts/oauth/token").post(form.build()).build());
    }

    private static JSONObject request(Request request) throws Exception {
        try (var response = HTTP.newCall(request).execute()) {
            byte[] data = response.body().byteStream().readNBytes(131073);
            if (data.length > 131072) throw new IOException();
            var json = new JSONObject(new String(data, StandardCharsets.UTF_8));
            if (response.code() == 200) return json;
            JSONObject detail = json.optJSONObject("error");
            String code = detail == null ? json.optString("error") : detail.optString("code");
            if (INVALID.contains(code)) throw new ChatGptAuth.SignInRequired();
            if ("access_denied".equals(code)) throw new ChatGptAuth.PlanDenied();
            throw new IOException();
        }
    }

    static boolean revoke(JSONObject profile) {
        if (profile.optString("refresh_token").isEmpty()) return true;
        var form = new FormBody.Builder().add("client_id", profile.optString("client_id"))
                .add("token_type_hint", "refresh_token").add("token", profile.optString("refresh_token")).build();
        var request = new Request.Builder().url(ISSUER + "/api/accounts/oauth/revoke").post(form).build();
        for (int attempt = 0; attempt < 2; attempt++) {
            try (var response = HTTP.newCall(request).execute()) {
                if (response.code() < 500) return response.code() == 200;
            } catch (IOException ignored) {}
            if (attempt == 0) try { Thread.sleep(500); } catch (InterruptedException stopped) { return false; }
        }
        return false;
    }

    static boolean allowed(JSONObject profile) {
        var scopes = Arrays.asList(profile.optString("scope").split("\\s+"));
        return scopes.contains(DIRECT) && scopes.contains("resource.invoke");
    }

    static JSONObject credentials(JSONObject profile, JSONObject token) throws Exception {
        String scope = token.optString("scope", profile.optString("scope"));
        JSONObject next = new JSONObject(profile.toString()).put("scope", scope);
        if (allowed(next) && (!"Bearer".equalsIgnoreCase(token.optString("token_type"))
                || !(token.opt("access_token") instanceof String access) || access.isBlank()
                || !(token.opt("refresh_token") instanceof String refresh) || refresh.isBlank()
                || token.optInt("expires_in") < 1)) throw new IOException();
        return next.put("access_token", token.optString("access_token"))
                .put("refresh_token", token.optString("refresh_token"))
                .put("expires", System.currentTimeMillis() + 1000L * token.optInt("expires_in"));
    }

    static JSONObject verify(String id, String client, String nonce, JSONArray keys) throws Exception {
        String[] parts = id.split("\\.", -1);
        if (parts.length != 3) throw new IOException();
        var decode = Base64.getUrlDecoder();
        var header = new JSONObject(new String(decode.decode(parts[0]), StandardCharsets.UTF_8));
        if (!"RS256".equals(header.opt("alg")) || header.optString("kid").isBlank()) throw new IOException();
        for (int i = 0; i < keys.length(); i++) {
            var key = keys.getJSONObject(i);
            if (!header.getString("kid").equals(key.opt("kid")) || !"RSA".equals(key.opt("kty"))
                    || !"RS256".equals(key.optString("alg", "RS256")) || !"sig".equals(key.optString("use", "sig"))) continue;
            var spec = new RSAPublicKeySpec(new BigInteger(1, decode.decode(key.getString("n"))),
                    new BigInteger(1, decode.decode(key.getString("e"))));
            var signature = Signature.getInstance("SHA256withRSA");
            signature.initVerify(KeyFactory.getInstance("RSA").generatePublic(spec));
            signature.update(Wire.utf8(parts[0] + "." + parts[1]));
            if (!signature.verify(decode.decode(parts[2]))) throw new IOException();
            var claims = new JSONObject(new String(decode.decode(parts[1]), StandardCharsets.UTF_8));
            long now = System.currentTimeMillis() / 1000;
            if (!ISSUER.equals(claims.opt("iss")) || !audience(claims, client)
                    || !nonce.equals(claims.opt("nonce")) || claims.optLong("exp") <= now || claims.optLong("nbf") > now
                    || !(claims.opt("sub") instanceof String sub) || sub.isBlank()) throw new IOException();
            return claims;
        }
        throw new IOException();
    }

    private static boolean audience(JSONObject claims, String client) {
        if (claims.has("azp") && !client.equals(claims.opt("azp"))) return false;
        JSONArray audiences = claims.optJSONArray("aud");
        if (audiences == null) return client.equals(claims.opt("aud"));
        if (audiences.length() > 1 && !claims.has("azp")) return false;
        for (int i = 0; i < audiences.length(); i++) if (client.equals(audiences.opt(i))) return true;
        return false;
    }

    private static String random() { byte[] bytes = new byte[32]; RANDOM.nextBytes(bytes); return encode(bytes); }
    private static String encode(byte[] bytes) { return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes); }
}
