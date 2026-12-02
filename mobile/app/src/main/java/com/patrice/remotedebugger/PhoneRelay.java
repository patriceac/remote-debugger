package com.patrice.remotedebugger;

import org.json.JSONObject;

import java.io.Closeable;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.Semaphore;
import java.util.concurrent.TimeUnit;

import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.Response;
import okhttp3.WebSocket;
import okhttp3.WebSocketListener;

final class PhoneRelay implements Closeable {
    interface Receiver { void accept(DesktopTransport.RelayPipe bridge) throws Exception; }

    private final OkHttpClient http = new OkHttpClient.Builder().followRedirects(false).followSslRedirects(false)
            .connectTimeout(8, TimeUnit.SECONDS).pingInterval(20, TimeUnit.SECONDS).build();
    private final PhoneAccess.Relay profile;
    private final String invitation, name, fingerprint, key = DesktopTransport.nonce();
    private final ScheduledExecutorService workers;
    private final Receiver receive;
    private final Runnable changed;
    private final Semaphore channels = new Semaphore(6);
    private WebSocket registration;
    private volatile boolean ready, stopping, closed;
    private volatile String publicAddress = "";

    PhoneRelay(PhoneAccess.Relay profile, String invitation, String name, String fingerprint,
               ScheduledExecutorService workers, Receiver receive, Runnable changed) {
        this.profile = profile; this.invitation = invitation; this.name = name; this.fingerprint = fingerprint;
        this.workers = workers; this.receive = receive; this.changed = changed;
    }

    void start() { workers.scheduleAtFixedRate(this::pulse, 0, 15, TimeUnit.SECONDS); }
    boolean ready() { return ready; }
    String publicAddress() { return publicAddress; }
    void stopAccepting() { stopping = true; }

    static boolean publicIpv4(String host) {
        if (!host.matches("(?:[0-9]{1,3}\\.){3}[0-9]{1,3}")) return false;
        try {
            var ip = java.net.InetAddress.getByName(host);
            int first = ip.getAddress()[0] & 255, second = ip.getAddress()[1] & 255;
            return !ip.isLoopbackAddress() && !ip.isLinkLocalAddress() && !ip.isSiteLocalAddress() &&
                    first > 0 && first < 224 && !(first == 100 && second >= 64 && second <= 127);
        } catch (java.net.UnknownHostException invalid) { return false; }
    }

    private Request.Builder request(String route) {
        return new Request.Builder().url(profile.origin().resolve("/v1/sessions/" + invitation + "/" + route).toString())
                .header("Authorization", "Bearer " + profile.accessKey()).header("X-Session-Key", key);
    }

    private synchronized void pulse() {
        if (closed || stopping) return;
        if (registration != null && registration.send("ping")) return;
        if (registration != null) registration.cancel();
        registration = http.newWebSocket(request("agent")
                .header("X-Computer-Name", URLEncoder.encode(name, StandardCharsets.UTF_8).replace("+", "%20"))
                .header("X-Computer-Fingerprint", fingerprint).build(), new WebSocketListener() {
            @Override public void onMessage(WebSocket socket, String text) { message(socket, text); }
            @Override public void onFailure(WebSocket socket, Throwable error, Response response) { lost(socket); }
            @Override public void onClosing(WebSocket socket, int code, String reason) { lost(socket); }
        });
    }

    private synchronized void message(WebSocket socket, String text) {
        if (closed || stopping || socket != registration || "pong".equals(text)) return;
        try {
            var message = new JSONObject(text);
            if ("registered".equals(message.optString("type"))) {
                String detected = message.optString("publicIp");
                publicAddress = publicIpv4(detected) ? detected : "";
                ready = true;
                changed.run();
            } else if (ready && "open".equals(message.optString("type"))) {
                String channel = message.optString("channel");
                if (!channel.matches("[a-f0-9]{32}") || !channels.tryAcquire()) return;
                try {
                    workers.execute(() -> {
                        try { if (!closed && !stopping) receive.accept(new DesktopTransport.RelayPipe(http, request("channels/" + channel).build(), false)); }
                        catch (Exception ignored) { /* A cancelled connection owns its retry. */ }
                        finally { channels.release(); }
                    });
                } catch (RejectedExecutionException stopped) { channels.release(); }
            }
        } catch (org.json.JSONException invalid) { lost(socket); }
    }

    private synchronized void lost(WebSocket socket) {
        socket.cancel();
        if (socket != registration) return;
        registration = null;
        ready = false;
        publicAddress = "";
        if (!closed) changed.run();
    }

    @Override public synchronized void close() {
        closed = true;
        ready = false;
        if (registration != null) registration.cancel();
        registration = null;
        http.dispatcher().cancelAll();
        http.connectionPool().evictAll();
    }
}
